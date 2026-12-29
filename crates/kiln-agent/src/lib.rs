pub mod backend;
pub mod error;
pub mod policy;
pub mod provider;
pub mod tools;

pub use backend::AgentBackend;
pub use error::AgentError;
pub use policy::{
    ApprovalDecision, ApprovalPrompter, ApprovalRequest, PolicyDecision, ToolPolicyGate,
};
pub use provider::{
    build_provider, ChatMessage, ContentPart, LlmProvider, LlmRequest, LlmResponse, LlmStreamEvent,
    Role, StreamSink, TokenUsage, ToolCall, ToolDefinition, ToolResult,
};
pub use tools::WorkspaceToolbox;
