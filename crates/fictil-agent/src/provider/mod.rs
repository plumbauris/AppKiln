pub mod anthropic;
pub mod cli_bridge;
pub mod cli_detect;
pub mod gemini;
pub mod openai;
pub mod sse;

use crate::error::{redact_error_message, AgentError};
use crate::provider::anthropic::AnthropicProvider;
use crate::provider::cli_bridge::CliBridgeProvider;
pub use crate::provider::cli_detect::{
    detect_all_local_clis, detect_local_cli, suggested_models_for_cli, CliAuthStatus,
    LocalCliStatus,
};
use crate::provider::gemini::GeminiProvider;
use crate::provider::openai::OpenAiProvider;
use crate::provider::sse::{SseEvent, SseParser};
use async_trait::async_trait;
use futures_util::StreamExt;
use fictil_core::{AiConfig, AiProviderKind, AiRetryPolicy, ResolvedAiTarget, SecretRedactor};
use reqwest::redirect::Policy;
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(crate) const DEFAULT_MAX_TOKENS: u32 = 4096;
pub(crate) const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub(crate) const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
pub(crate) const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
pub(crate) const ANTHROPIC_VERSION: &str = "2023-06-01";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MODELS_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ERROR_BODY_BYTES: usize = 1024 * 1024;
const MAX_MODELS_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_JSON_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_MODELS_PAGES: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchedModelInfo {
    pub id: String,
    pub display_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub call_id: String,
    pub name: String,
    pub content: String,
    pub is_error: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text(String),
    ImagePngBase64 { data: String },
    ToolCall(ToolCall),
    ToolResult(ToolResult),
    /// Anthropic extended thinking block preserved verbatim for multi-turn tool replay.
    AnthropicThinking {
        thinking: String,
        signature: String,
    },
    /// Anthropic redacted thinking block preserved verbatim for multi-turn tool replay.
    AnthropicRedactedThinking { data: String },
    /// OpenAI-compatible reasoning_content (e.g. DeepSeek Reasoner / Qwen / Moonshot)
    /// preserved for multi-turn tool replay.
    OpenAiReasoningContent(String),
    /// Gemini thought block (with optional text and opaque thoughtSignature) preserved
    /// for stateless multi-turn replay.
    GeminiThought {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thought_signature: Option<String>,
    },
    /// Gemini visible text part carrying an opaque thoughtSignature.
    GeminiSignedText {
        text: String,
        thought_signature: String,
    },
    /// Gemini functionCall part carrying an opaque thoughtSignature on the same Part object.
    GeminiSignedToolCall {
        call: ToolCall,
        thought_signature: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    pub parts: Vec<ContentPart>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters_schema: Value,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LlmStreamEvent {
    TextDelta(String),
    ToolCallReady(ToolCall),
    Usage(TokenUsage),
    Done,
}

pub type StreamSink = Arc<dyn Fn(LlmStreamEvent) + Send + Sync>;

#[derive(Clone, Debug)]
pub struct LlmRequest {
    pub system_prompt: Option<String>,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolDefinition>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LlmResponse {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: TokenUsage,
    pub stop_reason: Option<String>,
    /// Provider-native ordered assistant parts (including thinking/reasoning blocks
    /// and thought signatures) for stateless multi-turn tool-loop replay.
    pub replay_parts: Vec<ContentPart>,
}

impl LlmResponse {
    /// Builds the `Role::Assistant` `ContentPart` list to append to in-turn multi-step
    /// conversation history, preserving provider-native thinking/signature parts while
    /// redacting secrets from visible text.
    pub fn to_assistant_parts(&self, redactor: &SecretRedactor) -> Vec<ContentPart> {
        if !self.replay_parts.is_empty() {
            return self
                .replay_parts
                .iter()
                .map(|part| match part {
                    ContentPart::Text(text) => ContentPart::Text(redactor.redact(text)),
                    ContentPart::OpenAiReasoningContent(reasoning) => {
                        ContentPart::OpenAiReasoningContent(redactor.redact(reasoning))
                    }
                    // Preserve cryptographically signed thinking/signature blocks verbatim
                    // so Anthropic/Gemini multi-turn signature checks succeed.
                    other => other.clone(),
                })
                .collect();
        }
        let mut parts = Vec::new();
        if !self.text.is_empty() {
            parts.push(ContentPart::Text(redactor.redact(&self.text)));
        }
        for call in &self.tool_calls {
            parts.push(ContentPart::ToolCall(call.clone()));
        }
        parts
    }
}

#[async_trait]
pub trait LlmProvider: fmt::Debug + Send + Sync {
    fn provider_kind(&self) -> AiProviderKind;

    async fn stream_chat(
        &self,
        req: LlmRequest,
        sink: StreamSink,
        cancel: CancellationToken,
    ) -> Result<LlmResponse, AgentError>;
}

pub fn build_provider(config: &AiConfig, api_key: String) -> Result<Arc<dyn LlmProvider>, AgentError> {
    build_provider_with_proxy(config, api_key, true)
}

pub fn build_provider_with_proxy(
    config: &AiConfig,
    api_key: String,
    inherit_system_proxy: bool,
) -> Result<Arc<dyn LlmProvider>, AgentError> {
    build_provider_for_target(&config.resolve_active(), api_key, inherit_system_proxy)
}

pub fn build_provider_for_target(
    target: &ResolvedAiTarget,
    api_key: String,
    inherit_system_proxy: bool,
) -> Result<Arc<dyn LlmProvider>, AgentError> {
    let provider: Arc<dyn LlmProvider> = match target.protocol {
        AiProviderKind::OpenAiCompatible => Arc::new(OpenAiProvider::new_from_target(
            target,
            api_key,
            inherit_system_proxy,
        )?),
        AiProviderKind::Anthropic => Arc::new(AnthropicProvider::new_from_target(
            target,
            api_key,
            inherit_system_proxy,
        )?),
        AiProviderKind::Gemini => Arc::new(GeminiProvider::new_from_target(
            target,
            api_key,
            inherit_system_proxy,
        )?),
        AiProviderKind::ClaudeCli | AiProviderKind::CodexCli | AiProviderKind::GeminiCli => {
            Arc::new(CliBridgeProvider::new_from_target(
                target,
                inherit_system_proxy,
            )?)
        }
    };
    Ok(provider)
}

pub(crate) fn default_target_for_legacy(
    protocol: AiProviderKind,
    base_url: Option<&str>,
    model: &str,
) -> ResolvedAiTarget {
    ResolvedAiTarget {
        provider_id: String::new(),
        protocol,
        base_url: base_url.map(str::to_string),
        cli_path: None,
        secret_key_name: protocol.secret_key_name().to_string(),
        retry_policy: AiRetryPolicy::DefaultTransient,
        model_id: model.to_string(),
        context_window: None,
        max_output_tokens: None,
        inputs: fictil_core::AiModelInputs::default(),
        reasoning_enabled: false,
        active_reasoning_level: None,
        resolved_reasoning_param: None,
    }
}

pub(crate) fn merge_max_tokens(req_max: Option<u32>, model_max: Option<u32>) -> Option<u32> {
    match (req_max, model_max) {
        (Some(r), Some(m)) => Some(r.min(m)),
        (Some(r), None) => Some(r),
        (None, Some(m)) => Some(m),
        (None, None) => None,
    }
}

pub(crate) fn normalize_reasoning_param(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub async fn fetch_provider_models(
    protocol: AiProviderKind,
    base_url: Option<&str>,
    api_key: String,
    inherit_system_proxy: bool,
) -> Result<Vec<FetchedModelInfo>, AgentError> {
    fetch_provider_models_with_cli_path(protocol, base_url, None, api_key, inherit_system_proxy)
        .await
}

pub async fn fetch_provider_models_with_cli_path(
    protocol: AiProviderKind,
    base_url: Option<&str>,
    cli_path: Option<&str>,
    api_key: String,
    inherit_system_proxy: bool,
) -> Result<Vec<FetchedModelInfo>, AgentError> {
    if protocol.is_local_cli() {
        let status = detect_local_cli(protocol, cli_path, inherit_system_proxy).await;
        if !status.installed {
            return Err(AgentError::InvalidConfig(format!(
                "{} (`{}`) was not found. Install it or set a custom CLI path first.",
                status.display_name, status.command
            )));
        }
        return Ok(status.suggested_models);
    }

    let default_url = match protocol {
        AiProviderKind::OpenAiCompatible => DEFAULT_OPENAI_BASE_URL,
        AiProviderKind::Anthropic => DEFAULT_ANTHROPIC_BASE_URL,
        AiProviderKind::Gemini => DEFAULT_GEMINI_BASE_URL,
        AiProviderKind::ClaudeCli | AiProviderKind::CodexCli | AiProviderKind::GeminiCli => {
            unreachable!("handled above")
        }
    };
    let parsed_base = parse_base_url(base_url, default_url)?;
    let api_key = api_key.trim().to_string();
    let redactor = build_redactor(&api_key);

    match protocol {
        AiProviderKind::OpenAiCompatible => {
            if api_key.is_empty() && !is_loopback_url(&parsed_base) {
                return Err(AgentError::InvalidConfig(
                    "API key is required for non-loopback OpenAI-compatible endpoints".into(),
                ));
            }
        }
        AiProviderKind::Anthropic => {
            if api_key.is_empty() {
                return Err(AgentError::InvalidConfig(
                    "API key is required for Anthropic provider".into(),
                ));
            }
        }
        AiProviderKind::Gemini => {
            if api_key.is_empty() {
                return Err(AgentError::InvalidConfig(
                    "API key is required for Gemini provider".into(),
                ));
            }
        }
        AiProviderKind::ClaudeCli | AiProviderKind::CodexCli | AiProviderKind::GeminiCli => {
            unreachable!("handled above")
        }
    }

    let base_endpoint = build_models_endpoint(protocol, &parsed_base)?;
    let client = build_http_client(inherit_system_proxy)?;
    let provider_name = match protocol {
        AiProviderKind::OpenAiCompatible => "openai_compatible",
        AiProviderKind::Anthropic => "anthropic",
        AiProviderKind::Gemini => "gemini",
        AiProviderKind::ClaudeCli | AiProviderKind::CodexCli | AiProviderKind::GeminiCli => {
            unreachable!("handled above")
        }
    };

    let mut deduped: BTreeMap<String, String> = BTreeMap::new();
    let mut cursor: Option<String> = None;
    let mut seen_cursors: std::collections::HashSet<String> = std::collections::HashSet::new();

    for _page in 0..MAX_MODELS_PAGES {
        let mut page_url = base_endpoint.clone();
        if let Some(ref token) = cursor {
            match protocol {
                AiProviderKind::Anthropic => {
                    page_url.query_pairs_mut().append_pair("after_id", token);
                }
                AiProviderKind::Gemini => {
                    page_url.query_pairs_mut().append_pair("pageToken", token);
                }
                AiProviderKind::OpenAiCompatible
                | AiProviderKind::ClaudeCli
                | AiProviderKind::CodexCli
                | AiProviderKind::GeminiCli => {}
            }
        }

        let mut builder = client.get(page_url).timeout(MODELS_REQUEST_TIMEOUT);
        match protocol {
            AiProviderKind::OpenAiCompatible => {
                if !api_key.is_empty() {
                    builder = builder.bearer_auth(&api_key);
                }
            }
            AiProviderKind::Anthropic => {
                builder = builder
                    .header("x-api-key", &api_key)
                    .header("anthropic-version", ANTHROPIC_VERSION);
            }
            AiProviderKind::Gemini => {
                builder = builder.header("x-goog-api-key", &api_key);
            }
            AiProviderKind::ClaudeCli | AiProviderKind::CodexCli | AiProviderKind::GeminiCli => {
                unreachable!("handled above")
            }
        }

        let resp =
            send_and_check(provider_name, builder, &redactor, &CancellationToken::new()).await?;
        let body = read_bounded_body(resp, MAX_MODELS_BODY_BYTES, &redactor).await?;
        let raw_text = String::from_utf8_lossy(&body);
        let val = parse_json_payload(&redactor, &raw_text, "models list response")?;
        check_embedded_error(provider_name, &val, &redactor)?;
        collect_models_page(protocol, &val, &mut deduped)?;

        let next_cursor = extract_next_models_cursor(protocol, &val);
        match next_cursor {
            Some(tok) if seen_cursors.insert(tok.clone()) => cursor = Some(tok),
            _ => break,
        }
    }

    Ok(deduped
        .into_iter()
        .map(|(id, display_name)| FetchedModelInfo { id, display_name })
        .collect())
}

fn build_models_endpoint(protocol: AiProviderKind, base: &Url) -> Result<Url, AgentError> {
    let trimmed = base.as_str().trim_end_matches('/');
    let path = base.path().trim_end_matches('/');
    let full = match protocol {
        AiProviderKind::OpenAiCompatible => {
            if path.is_empty() {
                format!("{trimmed}/v1/models")
            } else {
                format!("{trimmed}/models")
            }
        }
        AiProviderKind::Anthropic => {
            if path.ends_with("/v1") {
                format!("{trimmed}/models")
            } else {
                format!("{trimmed}/v1/models")
            }
        }
        AiProviderKind::Gemini => {
            if path.ends_with("/v1beta") {
                format!("{trimmed}/models")
            } else {
                format!("{trimmed}/v1beta/models")
            }
        }
        AiProviderKind::ClaudeCli | AiProviderKind::CodexCli | AiProviderKind::GeminiCli => {
            return Err(AgentError::InvalidConfig(
                "local CLI protocols do not use an HTTP models endpoint".into(),
            ));
        }
    };
    Url::parse(&full).map_err(|err| AgentError::InvalidConfig(format!("invalid models URL: {err}")))
}

async fn read_bounded_body(
    resp: reqwest::Response,
    max_bytes: usize,
    redactor: &SecretRedactor,
) -> Result<Vec<u8>, AgentError> {
    if resp.content_length().is_some_and(|len| len > max_bytes as u64) {
        return Err(AgentError::Decode(format!(
            "models response exceeds maximum size ({max_bytes} bytes)"
        )));
    }
    let mut stream = resp.bytes_stream();
    let mut body = Vec::new();
    while let Some(item) = stream.next().await {
        let chunk = item.map_err(|err| {
            AgentError::Transport(redact_error_message(redactor, &err.to_string()))
        })?;
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(AgentError::Decode(format!(
                "models response exceeds maximum size ({max_bytes} bytes)"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn extract_next_models_cursor(protocol: AiProviderKind, val: &Value) -> Option<String> {
    match protocol {
        AiProviderKind::OpenAiCompatible => None,
        AiProviderKind::Anthropic => {
            if val.get("has_more").and_then(Value::as_bool) != Some(true) {
                return None;
            }
            val.get("last_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        }
        AiProviderKind::Gemini => val
            .get("nextPageToken")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        AiProviderKind::ClaudeCli | AiProviderKind::CodexCli | AiProviderKind::GeminiCli => None,
    }
}

fn collect_models_page(
    protocol: AiProviderKind,
    val: &Value,
    deduped: &mut BTreeMap<String, String>,
) -> Result<(), AgentError> {
    let mut insert = |raw_id: &str, raw_display: Option<&str>| {
        let id = raw_id.trim();
        if id.is_empty() {
            return;
        }
        let display = raw_display
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id);
        match deduped.get_mut(id) {
            Some(existing) => {
                if existing == id && display != id {
                    *existing = display.to_string();
                }
            }
            None => {
                deduped.insert(id.to_string(), display.to_string());
            }
        }
    };

    match protocol {
        AiProviderKind::OpenAiCompatible => {
            let items = val
                .get("data")
                .and_then(Value::as_array)
                .or_else(|| val.get("models").and_then(Value::as_array))
                .or_else(|| val.as_array())
                .ok_or_else(|| {
                    AgentError::Decode(
                        "OpenAI-compatible models response must contain a data/models array".into(),
                    )
                })?;
            for item in items {
                let Some(raw_id) = item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let display = item
                    .get("display_name")
                    .and_then(Value::as_str)
                    .or_else(|| item.get("displayName").and_then(Value::as_str))
                    .or_else(|| item.get("name").and_then(Value::as_str));
                insert(raw_id, display);
            }
        }
        AiProviderKind::Anthropic => {
            let items = val
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    AgentError::Decode("Anthropic models response must contain a data array".into())
                })?;
            for item in items {
                let Some(raw_id) = item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let display = item.get("display_name").and_then(Value::as_str);
                insert(raw_id, display);
            }
        }
        AiProviderKind::Gemini => {
            let items = val
                .get("models")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    AgentError::Decode("Gemini models response must contain a models array".into())
                })?;
            for item in items {
                let supported = match item.get("supportedGenerationMethods") {
                    None | Some(Value::Null) => true,
                    Some(Value::Array(methods)) => methods
                        .iter()
                        .any(|m| m.as_str() == Some("generateContent")),
                    Some(_) => false,
                };
                if !supported {
                    continue;
                }
                let Some(raw_name) = item.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let stripped = raw_name.trim().strip_prefix("models/").unwrap_or(raw_name);
                let display = item.get("displayName").and_then(Value::as_str);
                insert(stripped, display);
            }
        }
        AiProviderKind::ClaudeCli | AiProviderKind::CodexCli | AiProviderKind::GeminiCli => {}
    }

    Ok(())
}

pub(crate) fn is_json_content_type(resp: &reqwest::Response) -> bool {
    resp.headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|ct| {
            let media = ct.split(';').next().unwrap_or("").trim();
            media.eq_ignore_ascii_case("application/json")
                || media.to_ascii_lowercase().ends_with("+json")
        })
        .unwrap_or(false)
}

pub(crate) async fn read_bounded_json_body(
    resp: reqwest::Response,
    redactor: &SecretRedactor,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, AgentError> {
    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled);
    }
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_JSON_RESPONSE_BYTES as u64)
    {
        return Err(AgentError::Decode(format!(
            "JSON response exceeds maximum size ({MAX_JSON_RESPONSE_BYTES} bytes)"
        )));
    }
    let mut stream = resp.bytes_stream();
    let mut body = Vec::new();
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AgentError::Cancelled),
            item = stream.next() => item,
        };
        match next {
            Some(Ok(chunk)) => {
                if body.len().saturating_add(chunk.len()) > MAX_JSON_RESPONSE_BYTES {
                    return Err(AgentError::Decode(format!(
                        "JSON response exceeds maximum size ({MAX_JSON_RESPONSE_BYTES} bytes)"
                    )));
                }
                body.extend_from_slice(&chunk);
            }
            Some(Err(err)) => {
                return Err(AgentError::Transport(redact_error_message(
                    redactor,
                    &err.to_string(),
                )));
            }
            None => break,
        }
    }
    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled);
    }
    Ok(body)
}

pub(crate) fn build_http_client(inherit_system_proxy: bool) -> Result<reqwest::Client, AgentError> {
    let builder = reqwest::Client::builder()
        .redirect(Policy::none())
        .connect_timeout(CONNECT_TIMEOUT);
    fictil_sandbox::apply_system_proxy_to_reqwest(builder, inherit_system_proxy)
        .build()
        .map_err(|err| AgentError::InvalidConfig(format!("failed to build HTTP client: {err}")))
}

pub(crate) fn validate_model_non_empty(model: &str) -> Result<String, AgentError> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return Err(AgentError::InvalidConfig("model must not be empty".into()));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn parse_base_url(base_url: Option<&str>, default_url: &str) -> Result<Url, AgentError> {
    let raw = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_url);
    let parsed = Url::parse(raw)
        .map_err(|err| AgentError::InvalidConfig(format!("invalid base_url: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AgentError::InvalidConfig(format!(
            "unsupported base_url scheme {:?}",
            parsed.scheme()
        )));
    }
    if parsed.host().is_none() {
        return Err(AgentError::InvalidConfig("base_url must include a host".into()));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AgentError::InvalidConfig(
            "base_url must not contain embedded credentials".into(),
        ));
    }
    if parsed.query().is_some() {
        return Err(AgentError::InvalidConfig(
            "base_url must not contain a query string".into(),
        ));
    }
    if parsed.fragment().is_some() {
        return Err(AgentError::InvalidConfig(
            "base_url must not contain a fragment".into(),
        ));
    }
    Ok(parsed)
}

pub(crate) fn is_loopback_url(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    unbracketed
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

pub(crate) fn build_redactor(api_key: &str) -> SecretRedactor {
    if api_key.is_empty() {
        SecretRedactor::default()
    } else {
        SecretRedactor::new([api_key.to_string()])
    }
}

pub(crate) fn collect_system_texts(req: &LlmRequest) -> Vec<String> {
    let mut parts = Vec::new();
    if let Some(sys) = &req.system_prompt {
        if !sys.is_empty() {
            parts.push(sys.clone());
        }
    }
    for msg in &req.messages {
        if msg.role == Role::System {
            for part in &msg.parts {
                if let ContentPart::Text(text) = part {
                    if !text.is_empty() {
                        parts.push(text.clone());
                    }
                }
            }
        }
    }
    parts
}

pub(crate) async fn send_and_check(
    provider_name: &str,
    builder: reqwest::RequestBuilder,
    redactor: &SecretRedactor,
    cancel: &CancellationToken,
) -> Result<reqwest::Response, AgentError> {
    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled);
    }

    let resp = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(AgentError::Cancelled),
        res = builder.send() => res.map_err(|err| {
            AgentError::Transport(redact_error_message(redactor, &err.to_string()))
        })?,
    };

    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }

    Err(read_error_response(provider_name, status, resp, redactor, cancel).await)
}

const DEFAULT_TRANSIENT_DELAYS: &[Duration] =
    &[Duration::from_millis(600), Duration::from_millis(1800)];
const AGGRESSIVE_DELAYS: &[Duration] = &[
    Duration::from_millis(500),
    Duration::from_millis(1000),
    Duration::from_millis(2000),
    Duration::from_millis(4000),
];

fn retry_schedule(policy: AiRetryPolicy) -> (&'static [Duration], Duration) {
    match policy {
        AiRetryPolicy::None => (&[], Duration::ZERO),
        AiRetryPolicy::DefaultTransient => (DEFAULT_TRANSIENT_DELAYS, Duration::from_secs(10)),
        AiRetryPolicy::Aggressive => (AGGRESSIVE_DELAYS, Duration::from_secs(15)),
    }
}

fn is_retryable_status(status: StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504)
}

fn parse_retry_after_seconds(headers: &reqwest::header::HeaderMap, cap: Duration) -> Option<Duration> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let secs = raw.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(secs).min(cap))
}

pub(crate) async fn send_and_check_with_retry(
    provider_name: &str,
    retry_policy: AiRetryPolicy,
    build_req: impl Fn() -> reqwest::RequestBuilder,
    redactor: &SecretRedactor,
    cancel: &CancellationToken,
) -> Result<reqwest::Response, AgentError> {
    let (delays, retry_after_cap) = retry_schedule(retry_policy);
    let max_retries = delays.len();

    for attempt in 0..=max_retries {
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }

        let res = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AgentError::Cancelled),
            sent = build_req().send() => sent,
        };

        let delay = match res {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    return Ok(resp);
                }
                if attempt < max_retries && is_retryable_status(status) {
                    parse_retry_after_seconds(resp.headers(), retry_after_cap)
                        .unwrap_or(delays[attempt])
                } else {
                    return Err(
                        read_error_response(provider_name, status, resp, redactor, cancel).await,
                    );
                }
            }
            Err(err) => {
                let transport_err =
                    AgentError::Transport(redact_error_message(redactor, &err.to_string()));
                if attempt < max_retries {
                    delays[attempt]
                } else {
                    return Err(transport_err);
                }
            }
        };

        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AgentError::Cancelled),
            _ = tokio::time::sleep(delay) => {}
        }
    }

    unreachable!("retry loop always returns on final attempt")
}

async fn read_error_response(
    provider_name: &str,
    status: StatusCode,
    resp: reqwest::Response,
    redactor: &SecretRedactor,
    cancel: &CancellationToken,
) -> AgentError {
    let mut stream = resp.bytes_stream();
    let mut body = Vec::new();
    while body.len() < MAX_ERROR_BODY_BYTES {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => return AgentError::Cancelled,
            item = stream.next() => item,
        };
        match next {
            Some(Ok(chunk)) => {
                let remaining = MAX_ERROR_BODY_BYTES - body.len();
                let take = chunk.len().min(remaining);
                body.extend_from_slice(&chunk[..take]);
            }
            Some(Err(_)) | None => break,
        }
    }

    let raw_text = String::from_utf8_lossy(&body);
    let message = redact_error_message(redactor, &raw_text);
    let provider = provider_name.to_string();

    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => AgentError::Auth { provider, message },
        StatusCode::TOO_MANY_REQUESTS => AgentError::RateLimited { provider, message },
        _ => AgentError::Http {
            provider,
            status: status.as_u16(),
            message,
        },
    }
}

pub(crate) async fn stream_sse_events(
    resp: reqwest::Response,
    redactor: &SecretRedactor,
    cancel: &CancellationToken,
    mut on_event: impl FnMut(SseEvent) -> Result<bool, AgentError>,
) -> Result<(), AgentError> {
    let mut stream = resp.bytes_stream();
    let mut parser = SseParser::new();

    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AgentError::Cancelled),
            item = stream.next() => item,
        };
        match next {
            Some(Ok(chunk)) => {
                let events = parser
                    .push(&chunk)
                    .map_err(|err| redact_decode_error(redactor, err))?;
                for ev in events {
                    if cancel.is_cancelled() {
                        return Err(AgentError::Cancelled);
                    }
                    let keep_going = on_event(ev)?;
                    if cancel.is_cancelled() {
                        return Err(AgentError::Cancelled);
                    }
                    if !keep_going {
                        return Ok(());
                    }
                }
            }
            Some(Err(err)) => {
                return Err(AgentError::Transport(redact_error_message(
                    redactor,
                    &err.to_string(),
                )));
            }
            None => {
                if cancel.is_cancelled() {
                    return Err(AgentError::Cancelled);
                }
                if let Some(ev) = parser
                    .finish()
                    .map_err(|err| redact_decode_error(redactor, err))?
                {
                    let _ = on_event(ev)?;
                }
                if cancel.is_cancelled() {
                    return Err(AgentError::Cancelled);
                }
                return Ok(());
            }
        }
    }
}

fn redact_decode_error(redactor: &SecretRedactor, err: AgentError) -> AgentError {
    match err {
        AgentError::Decode(msg) => AgentError::Decode(redact_error_message(redactor, &msg)),
        other => other,
    }
}

pub(crate) fn parse_json_payload(
    redactor: &SecretRedactor,
    raw: &str,
    context: &str,
) -> Result<Value, AgentError> {
    serde_json::from_str(raw).map_err(|err| {
        AgentError::Decode(redact_error_message(
            redactor,
            &format!("failed to parse {context}: {err}"),
        ))
    })
}

pub(crate) fn check_embedded_error(
    provider_name: &str,
    value: &Value,
    redactor: &SecretRedactor,
) -> Result<(), AgentError> {
    if let Some(err_val) = value.get("error").filter(|v| !v.is_null()) {
        let raw = err_val
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| err_val.to_string());
        return Err(AgentError::Http {
            provider: provider_name.to_string(),
            status: 200,
            message: redact_error_message(redactor, &raw),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fictil_core::AiRetryPolicy;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::time::Instant;

    async fn spawn_http_sequence(
        responses: Vec<(u16, Vec<(&'static str, &'static str)>, String)>,
    ) -> (String, Arc<AtomicUsize>, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let count_srv = Arc::clone(&count);
        let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured_srv = Arc::clone(&captured);
        let responses = Arc::new(responses);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let idx = count_srv.fetch_add(1, Ordering::SeqCst);
                let (status, headers, body) = responses
                    .get(idx)
                    .or_else(|| responses.last())
                    .cloned()
                    .unwrap_or((500, Vec::new(), String::new()));
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                if n > 0 {
                    captured_srv
                        .lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&buf[..n]).to_string());
                }
                let reason = match status {
                    200 => "OK",
                    400 => "Bad Request",
                    401 => "Unauthorized",
                    429 => "Too Many Requests",
                    500 => "Internal Server Error",
                    503 => "Service Unavailable",
                    _ => "Status",
                };
                let mut raw = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in headers {
                    raw.push_str(&format!("{k}: {v}\r\n"));
                }
                raw.push_str("\r\n");
                raw.push_str(&body);
                let _ = socket.write_all(raw.as_bytes()).await;
            }
        });
        (format!("http://{addr}"), count, captured)
    }

    #[tokio::test]
    async fn send_with_retry_retries_429_and_500_then_succeeds_under_default_transient() {
        let (base, count, _) = spawn_http_sequence(vec![
            (429, vec![("Retry-After", "0")], r#"{"error":"rate"}"#.into()),
            (503, vec![], r#"{"error":"unavailable"}"#.into()),
            (200, vec![("Content-Type", "application/json")], r#"{"ok":true}"#.into()),
        ])
        .await;
        let client = build_http_client(false).unwrap();
        let redactor = build_redactor("sk-retry-test");
        let resp = send_and_check_with_retry(
            "test",
            AiRetryPolicy::DefaultTransient,
            || client.get(format!("{base}/ok")),
            &redactor,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(count.load(Ordering::SeqCst), 3);

        let (base_none, count_none, _) = spawn_http_sequence(vec![
            (429, vec![("Retry-After", "0")], r#"{"error":"rate"}"#.into()),
            (200, vec![], r#"{"ok":true}"#.into()),
        ])
        .await;
        let err = send_and_check_with_retry(
            "test",
            AiRetryPolicy::None,
            || client.get(format!("{base_none}/ok")),
            &redactor,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AgentError::RateLimited { .. }));
        assert_eq!(count_none.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn send_with_retry_does_not_retry_400_client_error() {
        let (base, count, _) = spawn_http_sequence(vec![
            (400, vec![], r#"{"error":"bad request"}"#.into()),
            (200, vec![], r#"{"ok":true}"#.into()),
        ])
        .await;
        let client = build_http_client(false).unwrap();
        let redactor = build_redactor("sk-400-test");
        let err = send_and_check_with_retry(
            "test",
            AiRetryPolicy::Aggressive,
            || client.get(format!("{base}/bad")),
            &redactor,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AgentError::Http { status: 400, .. }));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn send_with_retry_honors_cancellation_during_backoff() {
        let (base, count, _) = spawn_http_sequence(vec![
            (429, vec![("Retry-After", "5")], r#"{"error":"rate"}"#.into()),
            (200, vec![], r#"{"ok":true}"#.into()),
        ])
        .await;
        let client = build_http_client(false).unwrap();
        let redactor = build_redactor("sk-cancel-retry");
        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel_trigger.cancel();
        });
        let start = Instant::now();
        let err = send_and_check_with_retry(
            "test",
            AiRetryPolicy::DefaultTransient,
            || client.get(format!("{base}/retry")),
            &redactor,
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AgentError::Cancelled));
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn fetch_provider_models_parses_openai_anthropic_and_gemini_and_redacts_key() {
        let (openai_base, _, openai_req) = spawn_http_sequence(vec![(
            200,
            vec![("Content-Type", "application/json")],
            r#"{"data":[{"id":"z-model"},{"id":"a-model","display_name":"Model A"},{"id":"z-model"}]}"#.into(),
        )])
        .await;
        let openai_models = fetch_provider_models(
            AiProviderKind::OpenAiCompatible,
            Some(&format!("{openai_base}/v1")),
            String::new(),
            false,
        )
        .await
        .unwrap();
        let openai_raw = openai_req.lock().unwrap()[0].to_ascii_lowercase();
        assert!(openai_raw.starts_with("get /v1/models "));
        assert!(!openai_raw.contains("\r\nauthorization:"));
        assert_eq!(
            openai_models,
            vec![
                FetchedModelInfo {
                    id: "a-model".into(),
                    display_name: "Model A".into(),
                },
                FetchedModelInfo {
                    id: "z-model".into(),
                    display_name: "z-model".into(),
                },
            ]
        );

        let (anthropic_base, _, anthropic_req) = spawn_http_sequence(vec![(
            200,
            vec![("Content-Type", "application/json")],
            r#"{"data":[{"id":"claude-sonnet-4-5","display_name":"Claude Sonnet 4.5"}]}"#.into(),
        )])
        .await;
        let anthropic_err = fetch_provider_models(
            AiProviderKind::Anthropic,
            Some(&anthropic_base),
            String::new(),
            false,
        )
        .await
        .unwrap_err();
        assert!(matches!(anthropic_err, AgentError::InvalidConfig(_)));
        let anthropic_models = fetch_provider_models(
            AiProviderKind::Anthropic,
            Some(&anthropic_base),
            "sk-ant-fetch-secret".into(),
            false,
        )
        .await
        .unwrap();
        let ant_raw = anthropic_req.lock().unwrap()[0].to_ascii_lowercase();
        assert!(ant_raw.starts_with("get /v1/models "));
        assert!(ant_raw.contains("x-api-key: sk-ant-fetch-secret"));
        assert!(ant_raw.contains("anthropic-version: 2023-06-01"));
        assert_eq!(
            anthropic_models,
            vec![FetchedModelInfo {
                id: "claude-sonnet-4-5".into(),
                display_name: "Claude Sonnet 4.5".into(),
            }]
        );

        let (gemini_base, _, gemini_req) = spawn_http_sequence(vec![(
            200,
            vec![("Content-Type", "application/json")],
            r#"{"models":[{"name":"models/gemini-2.5-flash","displayName":"Gemini 2.5 Flash","supportedGenerationMethods":["generateContent"]},{"name":"models/embedding-001","supportedGenerationMethods":["embedContent"]},{"name":"models/gemini-legacy"}]}"#.into(),
        )])
        .await;
        let gemini_err = fetch_provider_models(
            AiProviderKind::Gemini,
            Some(&gemini_base),
            String::new(),
            false,
        )
        .await
        .unwrap_err();
        assert!(matches!(gemini_err, AgentError::InvalidConfig(_)));
        let gemini_models = fetch_provider_models(
            AiProviderKind::Gemini,
            Some(&gemini_base),
            "AIzaSyFetchSecret".into(),
            false,
        )
        .await
        .unwrap();
        let gem_raw = gemini_req.lock().unwrap()[0].to_ascii_lowercase();
        assert!(gem_raw.starts_with("get /v1beta/models "));
        assert!(gem_raw.contains("x-goog-api-key: aizasyfetchsecret"));
        assert_eq!(
            gemini_models,
            vec![
                FetchedModelInfo {
                    id: "gemini-2.5-flash".into(),
                    display_name: "Gemini 2.5 Flash".into(),
                },
                FetchedModelInfo {
                    id: "gemini-legacy".into(),
                    display_name: "gemini-legacy".into(),
                },
            ]
        );

        let secret = "sk-secret-fetch-redact-123";
        let (err_base, _, _) = spawn_http_sequence(vec![(
            401,
            vec![("Content-Type", "application/json")],
            format!(r#"{{"error":{{"message":"invalid key {secret}"}}}}"#),
        )])
        .await;
        let redacted_err = fetch_provider_models(
            AiProviderKind::OpenAiCompatible,
            Some(&format!("{err_base}/v1")),
            secret.into(),
            false,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(!redacted_err.contains(secret));
        assert!(redacted_err.contains(fictil_core::REDACTED_PLACEHOLDER));
    }

    #[tokio::test]
    async fn fetch_provider_models_paginates_anthropic_and_gemini() {
        let (ant_base, ant_count, ant_reqs) = spawn_http_sequence(vec![
            (
                200,
                vec![("Content-Type", "application/json")],
                r#"{"data":[{"id":"claude-1","display_name":"Claude 1"}],"has_more":true,"last_id":"claude-1"}"#.into(),
            ),
            (
                200,
                vec![("Content-Type", "application/json")],
                r#"{"data":[{"id":"claude-2","display_name":"Claude 2"}],"has_more":false,"last_id":"claude-2"}"#.into(),
            ),
        ])
        .await;
        let ant_models = fetch_provider_models(
            AiProviderKind::Anthropic,
            Some(&ant_base),
            "sk-ant-page-secret".into(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(ant_count.load(Ordering::SeqCst), 2);
        let ant_captured = ant_reqs.lock().unwrap();
        assert!(ant_captured[1].to_ascii_lowercase().starts_with("get /v1/models?after_id=claude-1 "));
        assert_eq!(ant_models.len(), 2);
        assert_eq!(ant_models[0].id, "claude-1");
        assert_eq!(ant_models[1].id, "claude-2");

        let (gem_base, gem_count, gem_reqs) = spawn_http_sequence(vec![
            (
                200,
                vec![("Content-Type", "application/json")],
                r#"{"models":[{"name":"models/gemini-2.0-flash","supportedGenerationMethods":["generateContent"]}],"nextPageToken":"page-2-tok"}"#.into(),
            ),
            (
                200,
                vec![("Content-Type", "application/json")],
                r#"{"models":[{"name":"models/gemini-2.5-pro","displayName":"Gemini 2.5 Pro","supportedGenerationMethods":["generateContent"]}]}"#.into(),
            ),
        ])
        .await;
        let gem_models = fetch_provider_models(
            AiProviderKind::Gemini,
            Some(&gem_base),
            "AIzaSyPageSecret".into(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(gem_count.load(Ordering::SeqCst), 2);
        let gem_captured = gem_reqs.lock().unwrap();
        assert!(gem_captured[1].to_ascii_lowercase().starts_with("get /v1beta/models?pagetoken=page-2-tok "));
        assert_eq!(gem_models.len(), 2);
        assert_eq!(gem_models[0].id, "gemini-2.0-flash");
        assert_eq!(gem_models[1].id, "gemini-2.5-pro");
    }
}
