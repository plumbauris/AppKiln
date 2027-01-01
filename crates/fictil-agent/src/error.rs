use fictil_core::SecretRedactor;
use thiserror::Error;

const MAX_ERROR_MESSAGE_CHARS: usize = 2048;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("authentication failed ({provider}): {message}")]
    Auth { provider: String, message: String },

    #[error("rate limited ({provider}): {message}")]
    RateLimited { provider: String, message: String },

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("http error ({provider}): {status} {message}")]
    Http {
        provider: String,
        status: u16,
        message: String,
    },

    #[error("transport error: {0}")]
    Transport(String),

    #[error("stream decode error: {0}")]
    Decode(String),

    #[error("request cancelled")]
    Cancelled,

    #[error("policy denied: {0}")]
    PolicyDenied(String),

    #[error("approval denied: {0}")]
    ApprovalDenied(String),

    #[error("unsupported project: {reason_en}")]
    Unsupported {
        reason_zh: String,
        reason_en: String,
        blockers: Vec<String>,
    },

    #[error("tool execution error: {0}")]
    ToolExecution(String),
}

pub(crate) fn redact_error_message(redactor: &SecretRedactor, raw: &str) -> String {
    let scrubbed = redactor.redact(raw);
    let trimmed = scrubbed.trim();
    if trimmed.chars().count() <= MAX_ERROR_MESSAGE_CHARS {
        return trimmed.to_string();
    }
    let truncated: String = trimmed.chars().take(MAX_ERROR_MESSAGE_CHARS).collect();
    format!("{truncated}...")
}
