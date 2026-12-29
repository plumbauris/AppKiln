/// Extension point for agent execution backends (in-process Rust loop or future CLI bridges).
pub trait AgentBackend: Send + Sync {
    fn id(&self) -> &str;
    fn supports_policy_gate(&self) -> bool;
}
