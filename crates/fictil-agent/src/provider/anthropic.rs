use crate::error::AgentError;
use crate::provider::{
    build_http_client, build_redactor, check_embedded_error, collect_system_texts,
    default_target_for_legacy, is_json_content_type, merge_max_tokens, normalize_reasoning_param,
    parse_base_url, parse_json_payload, read_bounded_json_body, send_and_check_with_retry,
    stream_sse_events, validate_model_non_empty, ContentPart, LlmProvider, LlmRequest, LlmResponse,
    LlmStreamEvent, Role, StreamSink, TokenUsage, ToolCall, ANTHROPIC_VERSION,
    DEFAULT_ANTHROPIC_BASE_URL, DEFAULT_MAX_TOKENS,
};
use async_trait::async_trait;
use fictil_core::{AiProviderKind, AiRetryPolicy, ResolvedAiTarget, SecretRedactor};
use reqwest::Url;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt;
use tokio_util::sync::CancellationToken;

const PROVIDER_NAME: &str = "anthropic";

pub struct AnthropicProvider {
    client: reqwest::Client,
    endpoint: Url,
    model: String,
    api_key: String,
    retry_policy: AiRetryPolicy,
    max_output_tokens: Option<u32>,
    resolved_reasoning_param: Option<String>,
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

#[derive(Default)]
struct PendingThinking {
    thinking: String,
    signature: String,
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
        let target = default_target_for_legacy(AiProviderKind::Anthropic, base_url, model);
        Self::new_from_target(&target, api_key, inherit_system_proxy)
    }

    pub fn new_from_target(
        target: &ResolvedAiTarget,
        api_key: String,
        inherit_system_proxy: bool,
    ) -> Result<Self, AgentError> {
        let model = validate_model_non_empty(&target.model_id)?;
        let api_key = api_key.trim().to_string();
        if api_key.is_empty() {
            return Err(AgentError::InvalidConfig(
                "API key is required for Anthropic provider".into(),
            ));
        }

        let parsed_base = parse_base_url(target.base_url.as_deref(), DEFAULT_ANTHROPIC_BASE_URL)?;
        let endpoint = build_endpoint(&parsed_base)?;
        let redactor = build_redactor(&api_key);
        let client = build_http_client(inherit_system_proxy)?;

        Ok(Self {
            client,
            endpoint,
            model,
            api_key,
            retry_policy: target.retry_policy,
            max_output_tokens: target.max_output_tokens,
            resolved_reasoning_param: normalize_reasoning_param(
                target.resolved_reasoning_param.as_deref(),
            ),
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
                            ContentPart::ToolCall(_)
                            | ContentPart::AnthropicThinking { .. }
                            | ContentPart::AnthropicRedactedThinking { .. }
                            | ContentPart::OpenAiReasoningContent(_)
                            | ContentPart::GeminiThought { .. }
                            | ContentPart::GeminiSignedText { .. }
                            | ContentPart::GeminiSignedToolCall { .. } => {}
                        }
                    }
                    ("user", out)
                }
                Role::Assistant => {
                    let mut out = Vec::new();
                    for part in &msg.parts {
                        match part {
                            ContentPart::AnthropicThinking {
                                thinking,
                                signature,
                            } => {
                                if !thinking.is_empty() || !signature.is_empty() {
                                    out.push(json!({
                                        "type": "thinking",
                                        "thinking": thinking,
                                        "signature": signature,
                                    }));
                                }
                            }
                            ContentPart::AnthropicRedactedThinking { data } => {
                                if !data.is_empty() {
                                    out.push(json!({
                                        "type": "redacted_thinking",
                                        "data": data,
                                    }));
                                }
                            }
                            ContentPart::Text(s) => out.push(json!({ "type": "text", "text": s })),
                            ContentPart::GeminiSignedText { text, .. } => {
                                out.push(json!({ "type": "text", "text": text }));
                            }
                            ContentPart::ToolCall(tc)
                            | ContentPart::GeminiSignedToolCall { call: tc, .. } => {
                                out.push(json!({
                                    "type": "tool_use",
                                    "id": tc.id,
                                    "name": tc.name,
                                    "input": tc.arguments,
                                }))
                            }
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

        let effective_max_tokens = merge_max_tokens(req.max_tokens, self.max_output_tokens);
        let mut max_tokens = effective_max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
        let mut thinking_budget: Option<u32> = None;

        if let Some(raw_reasoning) = self.resolved_reasoning_param.as_deref() {
            let normalized = raw_reasoning.to_ascii_lowercase();
            if !matches!(normalized.as_str(), "none" | "off" | "0") {
                let requested_budget = match normalized.parse::<u32>() {
                    Ok(0) => None,
                    Ok(n) => Some(n.clamp(1024, u32::MAX - 4096)),
                    Err(_) => Some(match normalized.as_str() {
                        "low" => 2048,
                        "medium" => 8192,
                        "high" => 16384,
                        _ => 8192,
                    }),
                };
                if let Some(requested_budget) = requested_budget {
                    if req.max_tokens.is_none() && self.max_output_tokens.is_none() {
                        max_tokens = max_tokens.max(requested_budget.saturating_add(4096));
                        thinking_budget = Some(requested_budget);
                    } else if max_tokens <= requested_budget {
                        if max_tokens > 1024 {
                            thinking_budget = Some(max_tokens.saturating_sub(512).max(1024));
                        }
                    } else {
                        thinking_budget = Some(requested_budget);
                    }
                }
            }
        }

        let mut body = json!({
            "model": self.model,
            "max_tokens": max_tokens,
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

        if let Some(budget_tokens) = thinking_budget {
            body["thinking"] = json!({
                "type": "enabled",
                "budget_tokens": budget_tokens,
            });
        } else if let Some(temperature) = req.temperature {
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

    fn parse_non_streaming_json(
        &self,
        val: &Value,
        sink: &StreamSink,
    ) -> Result<LlmResponse, AgentError> {
        check_embedded_error(PROVIDER_NAME, val, &self.redactor)?;

        let mut usage = TokenUsage::default();
        let mut saw_usage = false;
        if let Some(u) = val.get("usage") {
            saw_usage = true;
            usage.input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
            usage.output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
            usage.cache_read_tokens = u
                .get("cache_read_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            usage.cache_write_tokens = u
                .get("cache_creation_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
        }

        let stop_reason = val
            .get("stop_reason")
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut full_text = String::new();
        let mut tool_calls = Vec::new();
        let mut ordered_blocks: Vec<ContentPart> = Vec::new();
        let mut has_thinking = false;

        if let Some(blocks) = val.get("content").and_then(Value::as_array) {
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("thinking") => {
                        let thinking = block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let signature = block
                            .get("signature")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        if !thinking.is_empty() || !signature.is_empty() {
                            has_thinking = true;
                            ordered_blocks.push(ContentPart::AnthropicThinking {
                                thinking,
                                signature,
                            });
                        }
                    }
                    Some("redacted_thinking") => {
                        let data = block
                            .get("data")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        if !data.is_empty() {
                            has_thinking = true;
                            ordered_blocks.push(ContentPart::AnthropicRedactedThinking { data });
                        }
                    }
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                full_text.push_str(text);
                                sink(LlmStreamEvent::TextDelta(text.to_string()));
                                ordered_blocks.push(ContentPart::Text(text.to_string()));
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
                        let arguments = block.get("input").cloned().unwrap_or_else(|| json!({}));
                        let call = ToolCall {
                            id,
                            name,
                            arguments,
                        };
                        sink(LlmStreamEvent::ToolCallReady(call.clone()));
                        ordered_blocks.push(ContentPart::ToolCall(call.clone()));
                        tool_calls.push(call);
                    }
                    _ => {}
                }
            }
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
            replay_parts: if has_thinking {
                ordered_blocks
            } else {
                Vec::new()
            },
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
        let resp = send_and_check_with_retry(
            PROVIDER_NAME,
            self.retry_policy,
            || {
                self.client
                    .post(self.endpoint.clone())
                    .header("x-api-key", &self.api_key)
                    .header("anthropic-version", ANTHROPIC_VERSION)
                    .json(&payload)
            },
            &self.redactor,
            &cancel,
        )
        .await?;

        if is_json_content_type(&resp) {
            let body = read_bounded_json_body(resp, &self.redactor, &cancel).await?;
            let raw = String::from_utf8_lossy(&body);
            let val = parse_json_payload(&self.redactor, &raw, "Anthropic JSON response")?;
            return self.parse_non_streaming_json(&val, &sink);
        }

        let mut full_text = String::new();
        let mut pending_texts: BTreeMap<usize, String> = BTreeMap::new();
        let mut pending_thinking: BTreeMap<usize, PendingThinking> = BTreeMap::new();
        let mut pending_tools: BTreeMap<usize, PendingToolUse> = BTreeMap::new();
        let mut ordered_blocks: BTreeMap<usize, ContentPart> = BTreeMap::new();
        let mut has_thinking = false;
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
                                let initial = block
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                if !initial.is_empty() {
                                    full_text.push_str(&initial);
                                    sink(LlmStreamEvent::TextDelta(initial.clone()));
                                }
                                pending_texts.insert(idx, initial);
                            }
                            Some("thinking") => {
                                let thinking = block
                                    .get("thinking")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let signature = block
                                    .get("signature")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                pending_thinking
                                    .insert(idx, PendingThinking { thinking, signature });
                            }
                            Some("redacted_thinking") => {
                                if let Some(data) = block
                                    .get("data")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                {
                                    has_thinking = true;
                                    ordered_blocks.insert(
                                        idx,
                                        ContentPart::AnthropicRedactedThinking {
                                            data: data.to_string(),
                                        },
                                    );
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
                                        pending_texts.entry(idx).or_default().push_str(text);
                                        sink(LlmStreamEvent::TextDelta(text.to_string()));
                                    }
                                }
                            }
                            Some("thinking_delta") => {
                                if let Some(thinking) =
                                    delta.get("thinking").and_then(Value::as_str)
                                {
                                    pending_thinking
                                        .entry(idx)
                                        .or_default()
                                        .thinking
                                        .push_str(thinking);
                                }
                            }
                            Some("signature_delta") => {
                                if let Some(sig) = delta.get("signature").and_then(Value::as_str) {
                                    pending_thinking
                                        .entry(idx)
                                        .or_default()
                                        .signature
                                        .push_str(sig);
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
                    if let Some(text) = pending_texts.remove(&idx) {
                        if !text.is_empty() {
                            ordered_blocks.insert(idx, ContentPart::Text(text));
                        }
                    }
                    if let Some(th) = pending_thinking.remove(&idx) {
                        if !th.thinking.is_empty() || !th.signature.is_empty() {
                            has_thinking = true;
                            ordered_blocks.insert(
                                idx,
                                ContentPart::AnthropicThinking {
                                    thinking: th.thinking,
                                    signature: th.signature,
                                },
                            );
                        }
                    }
                    if let Some(acc) = pending_tools.remove(&idx) {
                        let call = self.finalize_tool_use(acc)?;
                        sink(LlmStreamEvent::ToolCallReady(call.clone()));
                        ordered_blocks.insert(idx, ContentPart::ToolCall(call.clone()));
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

        for (idx, text) in pending_texts {
            if !text.is_empty() {
                ordered_blocks.insert(idx, ContentPart::Text(text));
            }
        }
        for (idx, th) in pending_thinking {
            if !th.thinking.is_empty() || !th.signature.is_empty() {
                has_thinking = true;
                ordered_blocks.insert(
                    idx,
                    ContentPart::AnthropicThinking {
                        thinking: th.thinking,
                        signature: th.signature,
                    },
                );
            }
        }
        for (idx, acc) in pending_tools {
            let call = self.finalize_tool_use(acc)?;
            sink(LlmStreamEvent::ToolCallReady(call.clone()));
            ordered_blocks.insert(idx, ContentPart::ToolCall(call.clone()));
            tool_calls.push(call);
        }

        if saw_usage {
            sink(LlmStreamEvent::Usage(usage));
        }
        sink(LlmStreamEvent::Done);

        let replay_parts = if has_thinking {
            ordered_blocks.into_values().collect()
        } else {
            Vec::new()
        };

        Ok(LlmResponse {
            text: full_text,
            tool_calls,
            usage,
            stop_reason,
            replay_parts,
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

#[cfg(test)]
mod tests {
    use super::*;
    use fictil_core::{AiModelInputs, AiRetryPolicy, ResolvedAiTarget};

    fn make_target(max_output_tokens: Option<u32>, reasoning: Option<&str>) -> ResolvedAiTarget {
        ResolvedAiTarget {
            provider_id: "anthropic".into(),
            protocol: AiProviderKind::Anthropic,
            base_url: None,
            cli_path: None,
            secret_key_name: "ANTHROPIC_API_KEY".into(),
            retry_policy: AiRetryPolicy::DefaultTransient,
            model_id: "claude-sonnet-4-5".into(),
            context_window: Some(200_000),
            max_output_tokens,
            inputs: AiModelInputs::default(),
            reasoning_enabled: reasoning.is_some(),
            active_reasoning_level: reasoning.map(str::to_string),
            resolved_reasoning_param: reasoning.map(str::to_string),
        }
    }

    fn base_req(max_tokens: Option<u32>, temperature: Option<f32>) -> LlmRequest {
        LlmRequest {
            system_prompt: None,
            messages: Vec::new(),
            tools: Vec::new(),
            max_tokens,
            temperature,
        }
    }

    #[test]
    fn anthropic_thinking_maps_level_adjusts_max_tokens_and_omits_temperature() {
        let medium = AnthropicProvider::new_from_target(
            &make_target(None, Some("medium")),
            "sk-ant-test".into(),
            false,
        )
        .unwrap();
        let medium_body = medium.build_payload(&base_req(None, Some(0.2)));
        assert_eq!(
            medium_body["thinking"],
            json!({ "type": "enabled", "budget_tokens": 8192 })
        );
        assert!(medium_body["max_tokens"].as_u64().unwrap() > 8192);
        assert!(medium_body.get("temperature").is_none());

        let numeric = AnthropicProvider::new_from_target(
            &make_target(Some(16_384), Some("4096")),
            "sk-ant-test".into(),
            false,
        )
        .unwrap();
        let numeric_body = numeric.build_payload(&base_req(None, Some(0.0)));
        assert_eq!(
            numeric_body["thinking"],
            json!({ "type": "enabled", "budget_tokens": 4096 })
        );
        assert_eq!(numeric_body["max_tokens"], 16_384);
        assert!(numeric_body.get("temperature").is_none());

        let off = AnthropicProvider::new_from_target(
            &make_target(Some(8_192), Some("off")),
            "sk-ant-test".into(),
            false,
        )
        .unwrap();
        let off_body = off.build_payload(&base_req(None, Some(0.5)));
        assert!(off_body.get("thinking").is_none());
        assert_eq!(off_body["temperature"], 0.5);

        let none = AnthropicProvider::new_from_target(
            &make_target(Some(8_192), None),
            "sk-ant-test".into(),
            false,
        )
        .unwrap();
        let none_body = none.build_payload(&base_req(None, Some(0.5)));
        assert!(none_body.get("thinking").is_none());
        assert_eq!(none_body["temperature"], 0.5);

        let clamped_mid = AnthropicProvider::new_from_target(
            &make_target(Some(2048), Some("high")),
            "sk-ant-test".into(),
            false,
        )
        .unwrap();
        let clamped_body = clamped_mid.build_payload(&base_req(None, Some(0.1)));
        assert_eq!(
            clamped_body["thinking"],
            json!({ "type": "enabled", "budget_tokens": 1536 })
        );
        assert_eq!(clamped_body["max_tokens"], 2048);
        assert!(clamped_body.get("temperature").is_none());

        let clamped_tiny = AnthropicProvider::new_from_target(
            &make_target(Some(1024), Some("high")),
            "sk-ant-test".into(),
            false,
        )
        .unwrap();
        let tiny_body = clamped_tiny.build_payload(&base_req(None, Some(0.25)));
        assert!(tiny_body.get("thinking").is_none());
        assert_eq!(tiny_body["temperature"], 0.25);

        let double_zero = AnthropicProvider::new_from_target(
            &make_target(Some(8_192), Some("00")),
            "sk-ant-test".into(),
            false,
        )
        .unwrap();
        let double_zero_body = double_zero.build_payload(&base_req(None, Some(0.5)));
        assert!(double_zero_body.get("thinking").is_none());
        assert_eq!(double_zero_body["temperature"], 0.5);

        let below_min = AnthropicProvider::new_from_target(
            &make_target(Some(16_384), Some("512")),
            "sk-ant-test".into(),
            false,
        )
        .unwrap();
        let below_min_body = below_min.build_payload(&base_req(None, Some(0.2)));
        assert_eq!(
            below_min_body["thinking"],
            json!({ "type": "enabled", "budget_tokens": 1024 })
        );
        assert_eq!(below_min_body["max_tokens"], 16_384);
        assert!(below_min_body.get("temperature").is_none());

        let u32_max = AnthropicProvider::new_from_target(
            &make_target(None, Some("4294967295")),
            "sk-ant-test".into(),
            false,
        )
        .unwrap();
        let u32_max_body = u32_max.build_payload(&base_req(None, Some(0.2)));
        let max_budget = u32_max_body["thinking"]["budget_tokens"].as_u64().unwrap();
        let max_tokens_out = u32_max_body["max_tokens"].as_u64().unwrap();
        assert_eq!(max_budget, (u32::MAX - 4096) as u64);
        assert!(max_tokens_out > max_budget);
        assert!(u32_max_body.get("temperature").is_none());
    }
}
