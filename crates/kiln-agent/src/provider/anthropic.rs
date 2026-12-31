use crate::error::AgentError;
use crate::provider::{
    build_http_client, build_redactor, check_embedded_error, collect_system_texts, parse_base_url,
    parse_json_payload, send_and_check, stream_sse_events, validate_model_non_empty, ContentPart,
    LlmProvider, LlmRequest, LlmResponse, LlmStreamEvent, Role, StreamSink, TokenUsage, ToolCall,
    DEFAULT_MAX_TOKENS,
};
use async_trait::async_trait;
use kiln_core::{AiProviderKind, SecretRedactor};
use reqwest::Url;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt;
use tokio_util::sync::CancellationToken;

const PROVIDER_NAME: &str = "anthropic";
const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
const ANTHROPIC_VERSION: &str = "2023-06-01";

pub struct AnthropicProvider {
    client: reqwest::Client,
    endpoint: Url,
    model: String,
    api_key: String,
    redactor: SecretRedactor,
}

impl fmt::Debug for AnthropicProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnthropicProvider")
            .field("endpoint", &self.endpoint.as_str())
            .field("model", &self.model)
            .field("api_key", &"[REDACTED]")
            .finish()
    }
}

struct PendingToolUse {
    id: String,
    name: String,
    partial_json: String,
    initial_input: Value,
}

impl AnthropicProvider {
    pub fn new(base_url: Option<&str>, model: &str, api_key: String) -> Result<Self, AgentError> {
        Self::new_with_proxy(base_url, model, api_key, true)
    }

    pub fn new_with_proxy(
        base_url: Option<&str>,
        model: &str,
        api_key: String,
        inherit_system_proxy: bool,
    ) -> Result<Self, AgentError> {
        let model = validate_model_non_empty(model)?;
        let api_key = api_key.trim().to_string();
        if api_key.is_empty() {
            return Err(AgentError::InvalidConfig(
                "API key is required for Anthropic provider".into(),
            ));
        }

        let parsed_base = parse_base_url(base_url, DEFAULT_ANTHROPIC_BASE_URL)?;
        let endpoint = build_endpoint(&parsed_base)?;
        let redactor = build_redactor(&api_key);
        let client = build_http_client(inherit_system_proxy)?;

        Ok(Self {
            client,
            endpoint,
            model,
            api_key,
            redactor,
        })
    }

    fn build_payload(&self, req: &LlmRequest) -> Value {
        let system_texts = collect_system_texts(req);
        let mut messages: Vec<(String, Vec<Value>)> = Vec::new();

        for msg in &req.messages {
            let (role, mut blocks) = match msg.role {
                Role::System => continue,
                Role::User | Role::Tool => {
                    let mut out = Vec::new();
                    for part in &msg.parts {
                        match part {
                            ContentPart::Text(s) => out.push(json!({ "type": "text", "text": s })),
                            ContentPart::ImagePngBase64 { data } => out.push(json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": "image/png",
                                    "data": data,
                                }
                            })),
                            ContentPart::ToolResult(tr) => {
                                let mut block = json!({
                                    "type": "tool_result",
                                    "tool_use_id": tr.call_id,
                                    "content": tr.content,
                                });
                                if tr.is_error {
                                    block["is_error"] = json!(true);
                                }
                                out.push(block);
                            }
                            ContentPart::ToolCall(_) => {}
                        }
                    }
                    ("user", out)
                }
                Role::Assistant => {
                    let mut out = Vec::new();
                    for part in &msg.parts {
                        match part {
                            ContentPart::Text(s) => out.push(json!({ "type": "text", "text": s })),
                            ContentPart::ToolCall(tc) => out.push(json!({
                                "type": "tool_use",
                                "id": tc.id,
                                "name": tc.name,
                                "input": tc.arguments,
                            })),
                            _ => {}
                        }
                    }
                    ("assistant", out)
                }
            };

            if blocks.is_empty() {
                continue;
            }
            if let Some((last_role, last_blocks)) = messages.last_mut() {
                if last_role == role {
                    last_blocks.append(&mut blocks);
                    continue;
                }
            }
            messages.push((role.to_string(), blocks));
        }

        let formatted_messages: Vec<Value> = messages
            .into_iter()
            .map(|(role, content)| json!({ "role": role, "content": content }))
            .collect();

        let mut body = json!({
            "model": self.model,
            "max_tokens": req.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            "stream": true,
            "messages": formatted_messages,
        });

        if !system_texts.is_empty() {
            let last_idx = system_texts.len() - 1;
            let system_blocks: Vec<Value> = system_texts
                .into_iter()
                .enumerate()
                .map(|(idx, text)| {
                    if idx == last_idx {
                        json!({
                            "type": "text",
                            "text": text,
                            "cache_control": { "type": "ephemeral" },
                        })
                    } else {
                        json!({ "type": "text", "text": text })
                    }
                })
                .collect();
            body["system"] = Value::Array(system_blocks);
        }

        if !req.tools.is_empty() {
            let tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "input_schema": t.parameters_schema,
                    })
                })
                .collect();
            body["tools"] = Value::Array(tools);
        }

        if let Some(temperature) = req.temperature {
            body["temperature"] = json!(temperature);
        }

        body
    }

    fn finalize_tool_use(&self, acc: PendingToolUse) -> Result<ToolCall, AgentError> {
        let arguments = if acc.partial_json.trim().is_empty() {
            if acc.initial_input.is_null() {
                json!({})
            } else {
                acc.initial_input
            }
        } else {
            parse_json_payload(
                &self.redactor,
                &acc.partial_json,
                "Anthropic tool_use input_json_delta",
            )?
        };
        Ok(ToolCall {
            id: acc.id,
            name: acc.name,
            arguments,
        })
    }
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
    fn provider_kind(&self) -> AiProviderKind {
        AiProviderKind::Anthropic
    }

    async fn stream_chat(
        &self,
        req: LlmRequest,
        sink: StreamSink,
        cancel: CancellationToken,
    ) -> Result<LlmResponse, AgentError> {
        let payload = self.build_payload(&req);
        let builder = self
            .client
            .post(self.endpoint.clone())
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&payload);

        let resp = send_and_check(PROVIDER_NAME, builder, &self.redactor, &cancel).await?;

        let mut full_text = String::new();
        let mut pending_tools: BTreeMap<usize, PendingToolUse> = BTreeMap::new();
        let mut tool_calls = Vec::new();
        let mut usage = TokenUsage::default();
        let mut saw_usage = false;
        let mut stop_reason: Option<String> = None;

        stream_sse_events(resp, &self.redactor, &cancel, |ev| {
            let data = ev.data.trim();
            if data.is_empty() {
                return Ok(true);
            }

            let val = parse_json_payload(&self.redactor, data, "Anthropic SSE event")?;
            let event_type = ev
                .event
                .as_deref()
                .or_else(|| val.get("type").and_then(Value::as_str))
                .unwrap_or("");

            match event_type {
                "message_start" => {
                    if let Some(u) = val.get("message").and_then(|m| m.get("usage")) {
                        saw_usage = true;
                        usage.input_tokens = u
                            .get("input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(usage.input_tokens);
                        usage.output_tokens = u
                            .get("output_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(usage.output_tokens);
                        usage.cache_read_tokens = u
                            .get("cache_read_input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(usage.cache_read_tokens);
                        usage.cache_write_tokens = u
                            .get("cache_creation_input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(usage.cache_write_tokens);
                    }
                }
                "content_block_start" => {
                    let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    if let Some(block) = val.get("content_block") {
                        match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(text) = block.get("text").and_then(Value::as_str) {
                                    if !text.is_empty() {
                                        full_text.push_str(text);
                                        sink(LlmStreamEvent::TextDelta(text.to_string()));
                                    }
                                }
                            }
                            Some("tool_use") => {
                                let id = block
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let name = block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let initial_input =
                                    block.get("input").cloned().unwrap_or_else(|| json!({}));
                                pending_tools.insert(
                                    idx,
                                    PendingToolUse {
                                        id,
                                        name,
                                        partial_json: String::new(),
                                        initial_input,
                                    },
                                );
                            }
                            _ => {}
                        }
                    }
                }
                "content_block_delta" => {
                    let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    if let Some(delta) = val.get("delta") {
                        match delta.get("type").and_then(Value::as_str) {
                            Some("text_delta") => {
                                if let Some(text) = delta.get("text").and_then(Value::as_str) {
                                    if !text.is_empty() {
                                        full_text.push_str(text);
                                        sink(LlmStreamEvent::TextDelta(text.to_string()));
                                    }
                                }
                            }
                            Some("input_json_delta") => {
                                if let Some(part) = delta.get("partial_json").and_then(Value::as_str)
                                {
                                    if let Some(entry) = pending_tools.get_mut(&idx) {
                                        entry.partial_json.push_str(part);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "content_block_stop" => {
                    let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    if let Some(acc) = pending_tools.remove(&idx) {
                        let call = self.finalize_tool_use(acc)?;
                        sink(LlmStreamEvent::ToolCallReady(call.clone()));
                        tool_calls.push(call);
                    }
                }
                "message_delta" => {
                    if let Some(reason) = val
                        .get("delta")
                        .and_then(|d| d.get("stop_reason"))
                        .and_then(Value::as_str)
                    {
                        stop_reason = Some(reason.to_string());
                    }
                    if let Some(u) = val.get("usage") {
                        saw_usage = true;
                        usage.output_tokens = u
                            .get("output_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(usage.output_tokens);
                        usage.input_tokens = u
                            .get("input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(usage.input_tokens);
                        usage.cache_read_tokens = u
                            .get("cache_read_input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(usage.cache_read_tokens);
                        usage.cache_write_tokens = u
                            .get("cache_creation_input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(usage.cache_write_tokens);
                    }
                }
                "message_stop" => return Ok(false),
                "error" => check_embedded_error(PROVIDER_NAME, &val, &self.redactor)?,
                _ => {}
            }

            Ok(true)
        })
        .await?;

        for (_, acc) in pending_tools {
            let call = self.finalize_tool_use(acc)?;
            sink(LlmStreamEvent::ToolCallReady(call.clone()));
            tool_calls.push(call);
        }

        if saw_usage {
            sink(LlmStreamEvent::Usage(usage));
        }
        sink(LlmStreamEvent::Done);

        Ok(LlmResponse {
            text: full_text,
            tool_calls,
            usage,
            stop_reason,
        })
    }
}

fn build_endpoint(base: &Url) -> Result<Url, AgentError> {
    let trimmed = base.as_str().trim_end_matches('/');
    let path = base.path().trim_end_matches('/');
    let full = if path.ends_with("/v1") {
        format!("{trimmed}/messages")
    } else {
        format!("{trimmed}/v1/messages")
    };
    Url::parse(&full).map_err(|err| AgentError::InvalidConfig(format!("invalid endpoint URL: {err}")))
}
