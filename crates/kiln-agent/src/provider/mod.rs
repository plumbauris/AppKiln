pub mod anthropic;
pub mod gemini;
pub mod openai;
pub mod sse;

use crate::error::{redact_error_message, AgentError};
use crate::provider::anthropic::AnthropicProvider;
use crate::provider::gemini::GeminiProvider;
use crate::provider::openai::OpenAiProvider;
use crate::provider::sse::{SseEvent, SseParser};
use async_trait::async_trait;
use futures_util::StreamExt;
use kiln_core::{AiConfig, AiProviderKind, SecretRedactor};
use reqwest::redirect::Policy;
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(crate) const DEFAULT_MAX_TOKENS: u32 = 4096;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_ERROR_BODY_BYTES: usize = 1024 * 1024;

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

#[derive(Clone, Debug, PartialEq)]
pub struct LlmResponse {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: TokenUsage,
    pub stop_reason: Option<String>,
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
    let provider: Arc<dyn LlmProvider> = match config.provider {
        AiProviderKind::OpenAiCompatible => Arc::new(OpenAiProvider::new_with_proxy(
            config.base_url.as_deref(),
            &config.model,
            api_key,
            inherit_system_proxy,
        )?),
        AiProviderKind::Anthropic => Arc::new(AnthropicProvider::new_with_proxy(
            config.base_url.as_deref(),
            &config.model,
            api_key,
            inherit_system_proxy,
        )?),
        AiProviderKind::Gemini => Arc::new(GeminiProvider::new_with_proxy(
            config.base_url.as_deref(),
            &config.model,
            api_key,
            inherit_system_proxy,
        )?),
    };
    Ok(provider)
}

pub(crate) fn build_http_client(inherit_system_proxy: bool) -> Result<reqwest::Client, AgentError> {
    let builder = reqwest::Client::builder()
        .redirect(Policy::none())
        .connect_timeout(CONNECT_TIMEOUT);
    kiln_sandbox::apply_system_proxy_to_reqwest(builder, inherit_system_proxy)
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
