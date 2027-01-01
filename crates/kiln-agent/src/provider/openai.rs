use crate::error::AgentError;
use crate::provider::{
    build_http_client, build_redactor, check_embedded_error, collect_system_texts,
    default_target_for_legacy, is_loopback_url, merge_max_tokens, normalize_reasoning_param,
    parse_base_url, parse_json_payload, send_and_check_with_retry, stream_sse_events,
    validate_model_non_empty, ContentPart, LlmProvider, LlmRequest, LlmResponse, LlmStreamEvent,
    Role, StreamSink, TokenUsage, ToolCall, DEFAULT_OPENAI_BASE_URL,
};
use async_trait::async_trait;
use kiln_core::{AiProviderKind, AiRetryPolicy, ResolvedAiTarget, SecretRedactor};
use reqwest::Url;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt;
use tokio_util::sync::CancellationToken;

const PROVIDER_NAME: &str = "openai_compatible";

pub struct OpenAiProvider {
    client: reqwest::Client,
    endpoint: Url,
    is_official_openai: bool,
    model: String,
    api_key: String,
    retry_policy: AiRetryPolicy,
    max_output_tokens: Option<u32>,
    resolved_reasoning_param: Option<String>,
    redactor: SecretRedactor,
}

impl fmt::Debug for OpenAiProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key_display = if self.api_key.is_empty() {
            "(none)"
        } else {
            "[REDACTED]"
        };
        f.debug_struct("OpenAiProvider")
            .field("endpoint", &self.endpoint.as_str())
            .field("model", &self.model)
            .field("api_key", &key_display)
            .finish()
    }
}

#[derive(Default)]
struct PendingToolCall {
    id: String,
    name: String,
    arguments: String,
}

impl OpenAiProvider {
    pub fn new(base_url: Option<&str>, model: &str, api_key: String) -> Result<Self, AgentError> {
        Self::new_with_proxy(base_url, model, api_key, true)
    }

    pub fn new_with_proxy(
        base_url: Option<&str>,
        model: &str,
        api_key: String,
        inherit_system_proxy: bool,
    ) -> Result<Self, AgentError> {
        let target = default_target_for_legacy(AiProviderKind::OpenAiCompatible, base_url, model);
        Self::new_from_target(&target, api_key, inherit_system_proxy)
    }

    pub fn new_from_target(
        target: &ResolvedAiTarget,
        api_key: String,
        inherit_system_proxy: bool,
    ) -> Result<Self, AgentError> {
        let model = validate_model_non_empty(&target.model_id)?;
        let parsed_base = parse_base_url(target.base_url.as_deref(), DEFAULT_OPENAI_BASE_URL)?;
        let api_key = api_key.trim().to_string();
        if api_key.is_empty() && !is_loopback_url(&parsed_base) {
            return Err(AgentError::InvalidConfig(
                "API key is required for non-loopback OpenAI-compatible endpoints".into(),
            ));
        }

        let is_official_openai = parsed_base
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("api.openai.com"));
        let endpoint = build_endpoint(&parsed_base)?;
        let redactor = build_redactor(&api_key);
        let client = build_http_client(inherit_system_proxy)?;

        Ok(Self {
            client,
            endpoint,
            is_official_openai,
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
        let mut messages = Vec::new();
        for sys in collect_system_texts(req) {
            messages.push(json!({ "role": "system", "content": sys }));
        }

        for msg in &req.messages {
            match msg.role {
                Role::System => {}
                Role::User => {
                    let has_non_text = msg
                        .parts
                        .iter()
                        .any(|p| !matches!(p, ContentPart::Text(_)));
                    if !has_non_text {
                        let text = msg
                            .parts
                            .iter()
                            .filter_map(|p| match p {
                                ContentPart::Text(s) => Some(s.as_str()),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        messages.push(json!({ "role": "user", "content": text }));
                    } else {
                        let mut blocks = Vec::new();
                        for part in &msg.parts {
                            match part {
                                ContentPart::Text(s) => {
                                    blocks.push(json!({ "type": "text", "text": s }));
                                }
                                ContentPart::ImagePngBase64 { data } => {
                                    blocks.push(json!({
                                        "type": "image_url",
                                        "image_url": {
                                            "url": format!("data:image/png;base64,{data}")
                                        }
                                    }));
                                }
                                ContentPart::ToolResult(tr) => {
                                    if !blocks.is_empty() {
                                        messages.push(json!({ "role": "user", "content": std::mem::take(&mut blocks) }));
                                    }
                                    messages.push(json!({
                                        "role": "tool",
                                        "tool_call_id": tr.call_id,
                                        "content": tr.content,
                                    }));
                                }
                                ContentPart::ToolCall(_) => {}
                            }
                        }
                        if !blocks.is_empty() {
                            messages.push(json!({ "role": "user", "content": blocks }));
                        }
                    }
                }
                Role::Assistant => {
                    let mut text_parts = Vec::new();
                    let mut tool_calls = Vec::new();
                    for part in &msg.parts {
                        match part {
                            ContentPart::Text(s) => text_parts.push(s.as_str()),
                            ContentPart::ToolCall(tc) => {
                                let args = serde_json::to_string(&tc.arguments)
                                    .unwrap_or_else(|_| "{}".into());
                                tool_calls.push(json!({
                                    "id": tc.id,
                                    "type": "function",
                                    "function": {
                                        "name": tc.name,
                                        "arguments": args,
                                    }
                                }));
                            }
                            _ => {}
                        }
                    }
                    let text = text_parts.join("");
                    let mut obj = serde_json::Map::new();
                    obj.insert("role".into(), json!("assistant"));
                    if text.is_empty() && !tool_calls.is_empty() {
                        obj.insert("content".into(), Value::Null);
                    } else {
                        obj.insert("content".into(), json!(text));
                    }
                    if !tool_calls.is_empty() {
                        obj.insert("tool_calls".into(), Value::Array(tool_calls));
                    }
                    messages.push(Value::Object(obj));
                }
                Role::Tool => {
                    for part in &msg.parts {
                        if let ContentPart::ToolResult(tr) = part {
                            messages.push(json!({
                                "role": "tool",
                                "tool_call_id": tr.call_id,
                                "content": tr.content,
                            }));
                        }
                    }
                }
            }
        }

        let mut body = json!({
            "model": self.model,
            "stream": true,
            "stream_options": { "include_usage": true },
            "messages": messages,
        });

        if !req.tools.is_empty() {
            let tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.parameters_schema,
                        }
                    })
                })
                .collect();
            body["tools"] = Value::Array(tools);
        }

        let effective_max_tokens = merge_max_tokens(req.max_tokens, self.max_output_tokens);
        if let Some(reasoning_val) = self.resolved_reasoning_param.as_deref() {
            body["reasoning_effort"] = json!(reasoning_val);
            if let Some(max_tokens) = effective_max_tokens {
                if self.is_official_openai {
                    body["max_completion_tokens"] = json!(max_tokens);
                } else {
                    body["max_tokens"] = json!(max_tokens);
                }
            }
        } else {
            if let Some(max_tokens) = effective_max_tokens {
                body["max_tokens"] = json!(max_tokens);
            }
            if let Some(temperature) = req.temperature {
                body["temperature"] = json!(temperature);
            }
        }

        body
    }
}

#[async_trait]
impl LlmProvider for OpenAiProvider {
    fn provider_kind(&self) -> AiProviderKind {
        AiProviderKind::OpenAiCompatible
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
                let mut builder = self.client.post(self.endpoint.clone()).json(&payload);
                if !self.api_key.is_empty() {
                    builder = builder.bearer_auth(&self.api_key);
                }
                builder
            },
            &self.redactor,
            &cancel,
        )
        .await?;

        let mut full_text = String::new();
        let mut pending_calls: BTreeMap<usize, PendingToolCall> = BTreeMap::new();
        let mut usage = TokenUsage::default();
        let mut saw_usage = false;
        let mut stop_reason: Option<String> = None;

        stream_sse_events(resp, &self.redactor, &cancel, |ev| {
            let data = ev.data.trim();
            if data.is_empty() {
                return Ok(true);
            }
            if data == "[DONE]" {
                return Ok(false);
            }

            let val = parse_json_payload(&self.redactor, data, "OpenAI SSE chunk")?;
            check_embedded_error(PROVIDER_NAME, &val, &self.redactor)?;

            if let Some(u) = val.get("usage").filter(|v| v.is_object()) {
                saw_usage = true;
                usage.input_tokens = u
                    .get("prompt_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(usage.input_tokens);
                usage.output_tokens = u
                    .get("completion_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(usage.output_tokens);
                if let Some(cached) = u
                    .get("prompt_tokens_details")
                    .and_then(|d| d.get("cached_tokens"))
                    .and_then(Value::as_u64)
                {
                    usage.cache_read_tokens = cached;
                }
            }

            if let Some(choice) = val
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
            {
                if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                    stop_reason = Some(reason.to_string());
                }

                if let Some(delta) = choice.get("delta") {
                    if let Some(text) = delta.get("content").and_then(Value::as_str) {
                        if !text.is_empty() {
                            full_text.push_str(text);
                            sink(LlmStreamEvent::TextDelta(text.to_string()));
                        }
                    }

                    if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                        for tc in tcs {
                            let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                            let entry = pending_calls.entry(idx).or_default();
                            if let Some(id) = tc.get("id").and_then(Value::as_str) {
                                if !id.is_empty() {
                                    entry.id = id.to_string();
                                }
                            }
                            if let Some(func) = tc.get("function") {
                                if let Some(name) = func.get("name").and_then(Value::as_str) {
                                    entry.name.push_str(name);
                                }
                                if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                                    entry.arguments.push_str(args);
                                }
                            }
                        }
                    }
                }
            }

            Ok(true)
        })
        .await?;

        let mut tool_calls = Vec::with_capacity(pending_calls.len());
        for (idx, acc) in pending_calls {
            let arguments = if acc.arguments.trim().is_empty() {
                json!({})
            } else {
                parse_json_payload(&self.redactor, &acc.arguments, "OpenAI tool call arguments")?
            };
            let id = if acc.id.is_empty() {
                format!("openai-call-{idx}")
            } else {
                acc.id
            };
            let call = ToolCall {
                id,
                name: acc.name,
                arguments,
            };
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
    let full = if path.is_empty() {
        format!("{trimmed}/v1/chat/completions")
    } else {
        format!("{trimmed}/chat/completions")
    };
    Url::parse(&full).map_err(|err| AgentError::InvalidConfig(format!("invalid endpoint URL: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::{AiModelInputs, AiRetryPolicy, ResolvedAiTarget};

    fn make_target(base_url: Option<&str>, model_id: &str, max_output_tokens: Option<u32>, reasoning: Option<&str>) -> ResolvedAiTarget {
        ResolvedAiTarget {
            provider_id: "test".into(),
            protocol: AiProviderKind::OpenAiCompatible,
            base_url: base_url.map(str::to_string),
            secret_key_name: "OPENAI_API_KEY".into(),
            retry_policy: AiRetryPolicy::DefaultTransient,
            model_id: model_id.into(),
            context_window: Some(128_000),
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
    fn openai_reasoning_payload_official_vs_third_party_and_off() {
        let official = OpenAiProvider::new_from_target(
            &make_target(Some("https://api.openai.com/v1"), "o3-mini", Some(16_384), Some("high")),
            "sk-test-key".into(),
            false,
        )
        .unwrap();
        let official_body = official.build_payload(&base_req(None, Some(0.0)));
        assert_eq!(official_body["reasoning_effort"], "high");
        assert_eq!(official_body["max_completion_tokens"], 16_384);
        assert!(official_body.get("max_tokens").is_none());
        assert!(official_body.get("temperature").is_none());

        let third_party = OpenAiProvider::new_from_target(
            &make_target(Some("https://api.deepseek.com/v1"), "deepseek-reasoner", Some(8_192), Some("medium")),
            "sk-test-key".into(),
            false,
        )
        .unwrap();
        let third_party_body = third_party.build_payload(&base_req(None, Some(0.0)));
        assert_eq!(third_party_body["reasoning_effort"], "medium");
        assert_eq!(third_party_body["max_tokens"], 8_192);
        assert!(third_party_body.get("max_completion_tokens").is_none());
        assert!(third_party_body.get("temperature").is_none());

        let off = OpenAiProvider::new_from_target(
            &make_target(Some("https://api.openai.com/v1"), "gpt-4o-mini", Some(4_096), None),
            "sk-test-key".into(),
            false,
        )
        .unwrap();
        let off_body = off.build_payload(&base_req(Some(2_048), Some(0.0)));
        assert!(off_body.get("reasoning_effort").is_none());
        assert_eq!(off_body["max_tokens"], 2_048);
        assert_eq!(off_body["temperature"], 0.0);
    }
}
