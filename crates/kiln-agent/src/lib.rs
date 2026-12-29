pub mod backend;
pub mod error;
pub mod importer;
pub mod onboarding;
pub mod policy;
pub mod provider;
pub mod scanner;
pub mod tools;

pub use backend::AgentBackend;
pub use error::AgentError;
pub use importer::{
    import_source, list_builtin_templates, BuiltinTemplateInfo, ImportResult, ImportSource,
};
pub use onboarding::{
    wait_for_visible_window, ByokProxyProvisioner, OnboardingConfig, OnboardingDeps,
    OnboardingEvent, OnboardingEventSink, OnboardingOrchestrator, OnboardingOutcome,
    OnboardingPhase, SecretPrompter, SecretSubmission,
};
pub use policy::{
    ApprovalDecision, ApprovalPrompter, ApprovalRequest, PolicyDecision, ToolPolicyGate,
};
pub use provider::{
    build_provider, ChatMessage, ContentPart, LlmProvider, LlmRequest, LlmResponse, LlmStreamEvent,
    Role, StreamSink, TokenUsage, ToolCall, ToolDefinition, ToolResult,
};
pub use scanner::{scan_workspace, CompatibilityVerdict, ScanReport, SupportTier};
pub use tools::WorkspaceToolbox;
