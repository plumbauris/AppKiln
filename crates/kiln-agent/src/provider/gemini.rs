use crate::error::AgentError;
use crate::provider::{
    build_http_client, build_redactor, check_embedded_error, collect_system_texts,
    default_target_for_legacy, merge_max_tokens, normalize_reasoning_param, parse_base_url,
    parse_json_payload, send_and_check_with_retry, stream_sse_events, validate_model_non_empty,
    ContentPart, LlmProvider, LlmRequest, LlmResponse, LlmStreamEvent, Role, StreamSink,
    TokenUsage, ToolCall, DEFAULT_GEMINI_BASE_URL,
};
use async_trait::async_trait;
use kiln_core::{AiProviderKind, AiRetryPolicy, ResolvedAiTarget, SecretRedactor};
use reqwest::Url;
use serde_json::{json, Value};
use std::fmt;
use tokio_util::sync::CancellationToken;

const PROVIDER_NAME: &str = "gemini";

pub struct GeminiProvider {
    client: reqwest::Client,
    endpoint: Url,
    model: String,
    api_key: String,
    retry_policy: AiRetryPolicy,
    max_output_tokens: Option<u32>,
    resolved_reasoning_param: Option<String>,
    redactor: SecretRedactor,
}

impl fmt::Debug for GeminiProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiProvider")
            .field("endpoint", &self.endpoint.as_str())
            .field("model", &self.model)
            .field("api_key", &"[REDACTED]")
            .finish()
    }
}

impl GeminiProvider {
    pub fn new(base_url: Option<&str>, model: &str, api_key: String) -> Result<Self, AgentError> {
        Self::new_with_proxy(base_url, model, api_key, true)
    }

    pub fn new_with_proxy(
        base_url: Option<&str>,
        model: &str,
        api_key: String,
        inherit_system_proxy: bool,
    ) -> Result<Self, AgentError> {
        let target = default_target_for_legacy(AiProviderKind::Gemini, base_url, model);
        Self::new_from_target(&target, api_key, inherit_system_proxy)
    }

    pub fn new_from_target(
        target: &ResolvedAiTarget,
        api_key: String,
        inherit_system_proxy: bool,
    ) -> Result<Self, AgentError> {
        let model = validate_model_non_empty(&target.model_id)?;
        validate_gemini_model(&model)?;

        let api_key = api_key.trim().to_string();
        if api_key.is_empty() {
            return Err(AgentError::InvalidConfig(
                "API key is required for Gemini provider".into(),
            ));
        }

        let parsed_base = parse_base_url(target.base_url.as_deref(), DEFAULT_GEMINI_BASE_URL)?;
        let endpoint = build_endpoint(&parsed_base, &model)?;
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
        let mut contents: Vec<(String, Vec<Value>)> = Vec::new();

        for msg in &req.messages {
            let (role, mut parts) = match msg.role {
                Role::System => continue,
                Role::User | Role::Tool => {
                    let mut out = Vec::new();
                    for part in &msg.parts {
                        match part {
                            ContentPart::Text(s) => out.push(json!({ "text": s })),
                            ContentPart::ImagePngBase64 { data } => out.push(json!({
                                "inlineData": {
                                    "mimeType": "image/png",
                                    "data": data,
                                }
                            })),
                            ContentPart::ToolResult(tr) => {
                                let mut fr = serde_json::Map::new();
                                if !tr.call_id.is_empty() && !tr.call_id.starts_with("gemini-call-") {
                                    fr.insert("id".into(), json!(tr.call_id));
                                }
                                fr.insert("name".into(), json!(tr.name));
                                fr.insert(
                                    "response".into(),
                                    json!({
                                        "result": tr.content,
                                        "is_error": tr.is_error,
                                    }),
                                );
                                out.push(json!({ "functionResponse": Value::Object(fr) }));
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
                            ContentPart::Text(s) => out.push(json!({ "text": s })),
                            ContentPart::ToolCall(tc) => {
                                let mut fc = serde_json::Map::new();
                                if !tc.id.is_empty() && !tc.id.starts_with("gemini-call-") {
                                    fc.insert("id".into(), json!(tc.id));
                                }
                                fc.insert("name".into(), json!(tc.name));
                                fc.insert("args".into(), tc.arguments.clone());
                                out.push(json!({ "functionCall": Value::Object(fc) }));
                            }
                            _ => {}
                        }
                    }
                    ("model", out)
                }
            };

            if parts.is_empty() {
                continue;
            }
            if let Some((last_role, last_parts)) = contents.last_mut() {
                if last_role == role {
                    last_parts.append(&mut parts);
                    continue;
                }
            }
            contents.push((role.to_string(), parts));
        }

        let formatted_contents: Vec<Value> = contents
            .into_iter()
            .map(|(role, parts)| json!({ "role": role, "parts": parts }))
            .collect();

        let mut body = json!({ "contents": formatted_contents });

        if !system_texts.is_empty() {
            let sys_parts: Vec<Value> = system_texts
                .into_iter()
                .map(|text| json!({ "text": text }))
                .collect();
            body["systemInstruction"] = json!({ "parts": sys_parts });
        }

        if !req.tools.is_empty() {
            let declarations: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "parametersJsonSchema": t.parameters_schema,
                    })
                })
                .collect();
            body["tools"] = json!([{ "functionDeclarations": declarations }]);
        }

        let mut gen_cfg = serde_json::Map::new();
        if let Some(max_tokens) = merge_max_tokens(req.max_tokens, self.max_output_tokens) {
            gen_cfg.insert("maxOutputTokens".into(), json!(max_tokens));
        }
        if let Some(temperature) = req.temperature {
            gen_cfg.insert("temperature".into(), json!(temperature));
        }
        if let Some(raw_reasoning) = self.resolved_reasoning_param.as_deref() {
            let lower = raw_reasoning.to_ascii_lowercase();
            let thinking_cfg = if let Ok(budget) = lower.parse::<u32>() {
                json!({ "thinkingBudget": budget })
            } else if matches!(lower.as_str(), "none" | "off") {
                json!({ "thinkingBudget": 0 })
            } else {
                json!({ "thinkingLevel": raw_reasoning.to_uppercase() })
            };
            gen_cfg.insert("thinkingConfig".into(), thinking_cfg);
        }
        if !gen_cfg.is_empty() {
            body["generationConfig"] = Value::Object(gen_cfg);
        }

        body
    }
}

#[async_trait]
impl LlmProvider for GeminiProvider {
    fn provider_kind(&self) -> AiProviderKind {
        AiProviderKind::Gemini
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
                    .header("x-goog-api-key", &self.api_key)
                    .json(&payload)
            },
            &self.redactor,
            &cancel,
        )
        .await?;

        let mut full_text = String::new();
        let mut tool_calls = Vec::new();
        let mut next_call_idx: usize = 0;
        let mut usage = TokenUsage::default();
        let mut saw_usage = false;
        let mut stop_reason: Option<String> = None;

        stream_sse_events(resp, &self.redactor, &cancel, |ev| {
            let data = ev.data.trim();
            if data.is_empty() {
                return Ok(true);
            }

            let val = parse_json_payload(&self.redactor, data, "Gemini SSE event")?;
            check_embedded_error(PROVIDER_NAME, &val, &self.redactor)?;

            if let Some(u) = val.get("usageMetadata") {
                saw_usage = true;
                usage.input_tokens = u
                    .get("promptTokenCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(usage.input_tokens);
                usage.output_tokens = u
                    .get("candidatesTokenCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(usage.output_tokens);
                usage.cache_read_tokens = u
                    .get("cachedContentTokenCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(usage.cache_read_tokens);
            }

            if let Some(candidate) = val
                .get("candidates")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
            {
                if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
                    stop_reason = Some(reason.to_string());
                }

                if let Some(parts) = candidate
                    .get("content")
                    .and_then(|c| c.get("parts"))
                    .and_then(Value::as_array)
                {
                    for part in parts {
                        if part.get("thought").and_then(Value::as_bool) == Some(true) {
                            continue;
                        }
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                full_text.push_str(text);
                                sink(LlmStreamEvent::TextDelta(text.to_string()));
                            }
                        }

                        if let Some(fc) = part.get("functionCall") {
                            let name = fc
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let arguments = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                            let id = fc
                                .get("id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .unwrap_or_else(|| {
                                    let generated = format!("gemini-call-{next_call_idx}");
                                    next_call_idx += 1;
                                    generated
                                });
                            let call = ToolCall {
                                id,
                                name,
                                arguments,
                            };
                            sink(LlmStreamEvent::ToolCallReady(call.clone()));
                            tool_calls.push(call);
                        }
                    }
                }
            }

            Ok(true)
        })
        .await?;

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

fn validate_gemini_model(model: &str) -> Result<(), AgentError> {
    if model == "."
        || model == ".."
        || model.contains("..")
        || !model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(AgentError::InvalidConfig(format!(
            "invalid Gemini model identifier: {model:?}"
        )));
    }
    Ok(())
}

fn build_endpoint(base: &Url, model: &str) -> Result<Url, AgentError> {
    let trimmed = base.as_str().trim_end_matches('/');
    let path = base.path().trim_end_matches('/');
    let full = if path.ends_with("/v1beta") {
        format!("{trimmed}/models/{model}:streamGenerateContent?alt=sse")
    } else {
        format!("{trimmed}/v1beta/models/{model}:streamGenerateContent?alt=sse")
    };
    Url::parse(&full).map_err(|err| AgentError::InvalidConfig(format!("invalid endpoint URL: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::{AiModelInputs, AiRetryPolicy, ResolvedAiTarget};

    fn make_target(max_output_tokens: Option<u32>, reasoning: Option<&str>) -> ResolvedAiTarget {
        ResolvedAiTarget {
            provider_id: "gemini".into(),
            protocol: AiProviderKind::Gemini,
            base_url: None,
            secret_key_name: "GEMINI_API_KEY".into(),
            retry_policy: AiRetryPolicy::DefaultTransient,
            model_id: "gemini-2.5-flash".into(),
            context_window: Some(1_000_000),
            max_output_tokens,
            inputs: AiModelInputs::default(),
            reasoning_enabled: reasoning.is_some(),
            active_reasoning_level: reasoning.map(str::to_string),
            resolved_reasoning_param: reasoning.map(str::to_string),
        }
    }

    fn base_req(max_tokens: Option<u32>) -> LlmRequest {
        LlmRequest {
            system_prompt: None,
            messages: Vec::new(),
            tools: Vec::new(),
            max_tokens,
            temperature: None,
        }
    }

    #[test]
    fn gemini_thinking_config_handles_level_budget_and_off() {
        let high = GeminiProvider::new_from_target(
            &make_target(Some(8_192), Some("high")),
            "AIzaSyTestKey".into(),
            false,
        )
        .unwrap();
        let high_body = high.build_payload(&base_req(None));
        assert_eq!(high_body["generationConfig"]["maxOutputTokens"], 8_192);
        assert_eq!(
            high_body["generationConfig"]["thinkingConfig"],
            json!({ "thinkingLevel": "HIGH" })
        );

        let budget = GeminiProvider::new_from_target(
            &make_target(Some(8_192), Some("2048")),
            "AIzaSyTestKey".into(),
            false,
        )
        .unwrap();
        let budget_body = budget.build_payload(&base_req(Some(4_096)));
        assert_eq!(budget_body["generationConfig"]["maxOutputTokens"], 4_096);
        assert_eq!(
            budget_body["generationConfig"]["thinkingConfig"],
            json!({ "thinkingBudget": 2048 })
        );

        let off = GeminiProvider::new_from_target(
            &make_target(None, Some("off")),
            "AIzaSyTestKey".into(),
            false,
        )
        .unwrap();
        let off_body = off.build_payload(&base_req(None));
        assert_eq!(
            off_body["generationConfig"]["thinkingConfig"],
            json!({ "thinkingBudget": 0 })
        );

        let none = GeminiProvider::new_from_target(
            &make_target(None, None),
            "AIzaSyTestKey".into(),
            false,
        )
        .unwrap();
        let none_body = none.build_payload(&base_req(None));
        assert!(none_body.get("generationConfig").is_none());
    }
}
