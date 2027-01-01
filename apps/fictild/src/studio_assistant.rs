use crate::app_runner::redact_byok_token_patterns;
use crate::window_hub::current_unix_ms;
use async_trait::async_trait;
use fictil_agent::{
    is_trust_session_allowed, AgentError, ApprovalDecision, ApprovalRequest, ChatMessage,
    ContentPart, LlmProvider, Role, StudioAppSnapshotRef, StudioAssistantConfig,
    StudioAssistantDeps, StudioAssistantEvent, StudioAssistantEventSink,
    StudioAssistantOrchestrator, StudioAssistantTurnRequest, StudioHostActions,
    StudioScopedApprovalPrompter, StudioStartedJobRef,
};
use fictil_core::{SecretRedactor, Settings};
use fictil_sandbox::SandboxDriver;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_CHAT_MESSAGES: usize = 200;
const MAX_HISTORY_MESSAGES: usize = 64;
const MAX_TOOL_ACTIVITIES: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudioAssistantStatus {
    Idle,
    Running,
    AwaitingApproval,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioAssistantMessage {
    pub id: String,
    pub role: String,
    pub text: String,
    pub focused_app_id: Option<String>,
    pub focused_app_name: Option<String>,
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioToolActivityEntry {
    pub tool_name: String,
    pub target_app_id: Option<String>,
    pub summary: String,
    pub is_error: bool,
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct StudioAssistantSessionSnapshot {
    pub status: StudioAssistantStatus,
    pub focused_app_id: Option<String>,
    pub messages: Vec<StudioAssistantMessage>,
    pub streaming_text: String,
    pub tool_activities: Vec<StudioToolActivityEntry>,
    pub pending_approval: Option<ApprovalRequest>,
    pub last_snapshots: Vec<StudioAppSnapshotRef>,
    pub state_mutation_seq: u64,
    pub last_started_job: Option<StudioStartedJobRef>,
    pub error: Option<String>,
}

pub struct StartStudioTurnParams {
    pub settings: Settings,
    pub driver: Arc<dyn SandboxDriver>,
    pub git_exe: PathBuf,
    pub provider: Arc<dyn LlmProvider>,
    pub host: Arc<dyn StudioHostActions>,
    pub redactor: SecretRedactor,
    pub prompt: String,
    pub focused_app_id: Option<String>,
    pub focused_app_name: Option<String>,
    pub focused_app_diagnostics: Option<Value>,
    pub ui_language: String,
}

struct StudioAssistantState {
    status: StudioAssistantStatus,
    focused_app_id: Option<String>,
    messages: Vec<StudioAssistantMessage>,
    history: Vec<ChatMessage>,
    streaming_text: String,
    tool_activities: Vec<StudioToolActivityEntry>,
    pending_approval: Option<ApprovalRequest>,
    pending_approval_scope: Option<String>,
    approval_tx: Option<oneshot::Sender<ApprovalDecision>>,
    trusted_scopes: HashSet<String>,
    active_cancel: Option<CancellationToken>,
    active_turn_id: Option<String>,
    active_done_rx: Option<watch::Receiver<bool>>,
    last_snapshots: Vec<StudioAppSnapshotRef>,
    state_mutation_seq: u64,
    last_started_job: Option<StudioStartedJobRef>,
    error: Option<String>,
}

impl Default for StudioAssistantState {
    fn default() -> Self {
        Self {
            status: StudioAssistantStatus::Idle,
            focused_app_id: None,
            messages: Vec::new(),
            history: Vec::new(),
            streaming_text: String::new(),
            tool_activities: Vec::new(),
            pending_approval: None,
            pending_approval_scope: None,
            approval_tx: None,
            trusted_scopes: HashSet::new(),
            active_cancel: None,
            active_turn_id: None,
            active_done_rx: None,
            last_snapshots: Vec::new(),
            state_mutation_seq: 0,
            last_started_job: None,
            error: None,
        }
    }
}

impl StudioAssistantState {
    fn snapshot(&self) -> StudioAssistantSessionSnapshot {
        StudioAssistantSessionSnapshot {
            status: self.status,
            focused_app_id: self.focused_app_id.clone(),
            messages: self.messages.clone(),
            streaming_text: self.streaming_text.clone(),
            tool_activities: self.tool_activities.clone(),
            pending_approval: self.pending_approval.clone(),
            last_snapshots: self.last_snapshots.clone(),
            state_mutation_seq: self.state_mutation_seq,
            last_started_job: self.last_started_job.clone(),
            error: self.error.clone(),
        }
    }

    fn push_message(&mut self, msg: StudioAssistantMessage) {
        if self.messages.len() >= MAX_CHAT_MESSAGES {
            let overflow = self.messages.len() + 1 - MAX_CHAT_MESSAGES;
            self.messages.drain(..overflow);
        }
        self.messages.push(msg);
    }

    fn push_history(&mut self, msg: ChatMessage) {
        if self.history.len() >= MAX_HISTORY_MESSAGES {
            let overflow = self.history.len() + 1 - MAX_HISTORY_MESSAGES;
            self.history.drain(..overflow);
            while self
                .history
                .first()
                .is_some_and(|m| m.role == Role::Tool)
            {
                self.history.remove(0);
            }
        }
        self.history.push(msg);
    }

    fn push_tool_activity(&mut self, entry: StudioToolActivityEntry) {
        if self.tool_activities.len() >= MAX_TOOL_ACTIVITIES {
            let overflow = self.tool_activities.len() + 1 - MAX_TOOL_ACTIVITIES;
            self.tool_activities.drain(..overflow);
        }
        self.tool_activities.push(entry);
    }
}

#[derive(Clone, Default)]
pub struct StudioAssistantManager {
    inner: Arc<StdMutex<StudioAssistantState>>,
}

impl StudioAssistantManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> StudioAssistantSessionSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .snapshot()
    }

    pub fn has_active_turn(&self) -> bool {
        let state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active_turn_id.is_some()
            || state.active_cancel.is_some()
            || matches!(
                state.status,
                StudioAssistantStatus::Running | StudioAssistantStatus::AwaitingApproval
            )
    }

    #[cfg(test)]
    pub(crate) fn set_active_turn_for_test(&self, active: bool) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if active {
            state.status = StudioAssistantStatus::AwaitingApproval;
            state.active_turn_id = Some("test-turn".to_string());
        } else {
            state.status = StudioAssistantStatus::Idle;
            state.active_turn_id = None;
            state.active_cancel = None;
        }
    }

    pub fn pending_approval(&self) -> Option<ApprovalRequest> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pending_approval
            .clone()
    }

    pub fn start_turn(
        &self,
        params: StartStudioTurnParams,
    ) -> Result<StudioAssistantSessionSnapshot, String> {
        let turn_id = Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        let (done_tx, done_rx) = watch::channel(false);
        let redactor = Arc::new(params.redactor);
        let safe_prompt = redact_text_with(&redactor, &params.prompt);
        let safe_focused_name = params
            .focused_app_name
            .as_deref()
            .map(|n| redact_text_with(&redactor, n));

        let (conversation_history, initial_snapshot) = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.active_turn_id.is_some() || state.active_cancel.is_some() {
                return Err(
                    "a Studio assistant turn is already running or cancelling".to_string(),
                );
            }
            let history = state.history.clone();
            state.focused_app_id = params.focused_app_id.clone();
            state.push_message(StudioAssistantMessage {
                id: Uuid::new_v4().to_string(),
                role: "user".into(),
                text: safe_prompt.clone(),
                focused_app_id: params.focused_app_id.clone(),
                focused_app_name: safe_focused_name,
                timestamp_ms: current_unix_ms(),
            });
            state.streaming_text.clear();
            state.last_snapshots.clear();
            state.error = None;
            state.pending_approval = None;
            state.pending_approval_scope = None;
            state.approval_tx = None;
            state.status = StudioAssistantStatus::Running;
            state.active_cancel = Some(cancel.clone());
            state.active_turn_id = Some(turn_id.clone());
            state.active_done_rx = Some(done_rx);
            (history, state.snapshot())
        };

        let manager = self.clone();
        let task_turn_id = turn_id.clone();
        let task_cancel = cancel.clone();
        let task_redactor = Arc::clone(&redactor);
        let task_focused_id = params.focused_app_id.clone();

        tokio::spawn(async move {
            let approval_prompter = Arc::new(StudioAssistantPrompter {
                manager: manager.clone(),
                turn_id: task_turn_id.clone(),
                cancel: task_cancel.clone(),
            });

            let sink_manager = manager.clone();
            let sink_turn_id = task_turn_id.clone();
            let sink_redactor = Arc::clone(&redactor);
            let event_sink: StudioAssistantEventSink = Arc::new(move |event| {
                handle_studio_event(&sink_manager, &sink_turn_id, &sink_redactor, event);
            });

            let orchestrator = StudioAssistantOrchestrator::new(StudioAssistantDeps {
                settings: params.settings,
                driver: params.driver,
                git_exe: params.git_exe,
                provider: params.provider,
                host: params.host,
                approval_prompter,
                redactor: (*redactor).clone(),
                config: StudioAssistantConfig::default(),
                event_sink: Some(event_sink),
            });

            let turn_req = StudioAssistantTurnRequest {
                user_prompt: safe_prompt.clone(),
                focused_app_id: task_focused_id,
                focused_app_diagnostics: params.focused_app_diagnostics,
                conversation_history,
                ui_language: params.ui_language,
            };

            let result = orchestrator.run_turn(turn_req, task_cancel).await;
            let scrubbed_ok_text = result
                .as_ref()
                .ok()
                .map(|o| redact_text_with(&task_redactor, &o.assistant_text));
            let scrubbed_err_text = result
                .as_ref()
                .err()
                .filter(|e| !matches!(e, AgentError::Cancelled))
                .map(|e| redact_text_with(&task_redactor, &e.to_string()));

            let mut state = manager
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let is_current_turn = state.active_turn_id.as_deref() == Some(task_turn_id.as_str());
            if is_current_turn {
                state.active_cancel = None;
                state.active_turn_id = None;
                state.active_done_rx = None;
                state.pending_approval = None;
                state.pending_approval_scope = None;
                state.approval_tx.take();
                match result {
                    Ok(outcome) => {
                        let assistant_text = scrubbed_ok_text.unwrap_or_default();
                        state.push_history(ChatMessage {
                            role: Role::User,
                            parts: vec![ContentPart::Text(safe_prompt)],
                        });
                        if !assistant_text.is_empty() {
                            state.push_history(ChatMessage {
                                role: Role::Assistant,
                                parts: vec![ContentPart::Text(assistant_text.clone())],
                            });
                            state.push_message(StudioAssistantMessage {
                                id: Uuid::new_v4().to_string(),
                                role: "assistant".into(),
                                text: assistant_text,
                                focused_app_id: None,
                                focused_app_name: None,
                                timestamp_ms: current_unix_ms(),
                            });
                        }
                        if !outcome.snapshots.is_empty() {
                            state.last_snapshots = outcome.snapshots;
                        }
                        if let Some(last_job) = outcome.started_jobs.into_iter().last() {
                            state.last_started_job = Some(last_job);
                        }
                        state.streaming_text.clear();
                        state.error = None;
                        state.status = StudioAssistantStatus::Idle;
                    }
                    Err(AgentError::Cancelled) => {
                        state.streaming_text.clear();
                        state.error = None;
                        state.status = StudioAssistantStatus::Idle;
                    }
                    Err(_) => {
                        state.streaming_text.clear();
                        state.error = scrubbed_err_text;
                        state.status = StudioAssistantStatus::Error;
                    }
                }
            }
            drop(state);
            let _ = done_tx.send(true);
        });

        Ok(initial_snapshot)
    }

    pub fn respond_approval(
        &self,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), String> {
        let tx = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(pending) = state.pending_approval.as_ref() else {
                return Err("Studio assistant has no pending approval".into());
            };
            if pending.id != approval_id {
                return Err(format!(
                    "approval_id mismatch: expected '{}', got '{approval_id}'",
                    pending.id
                ));
            }
            let allow_trust =
                pending.allow_trust_session && is_trust_session_allowed(&pending.action_kind);
            let scope_key = state.pending_approval_scope.take();
            if decision == ApprovalDecision::TrustSession && allow_trust {
                if let Some(scope) = scope_key {
                    state.trusted_scopes.insert(scope);
                }
            }
            state.pending_approval = None;
            state.status = StudioAssistantStatus::Running;
            state
                .approval_tx
                .take()
                .ok_or_else(|| "Studio assistant approval channel already consumed".to_string())?
        };
        tx.send(decision)
            .map_err(|_| "Studio assistant is no longer waiting for approval".to_string())
    }

    pub fn cancel_turn(&self) -> StudioAssistantSessionSnapshot {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cancel) = state.active_cancel.as_ref() {
            cancel.cancel();
        }
        state.pending_approval = None;
        state.pending_approval_scope = None;
        state.approval_tx.take();
        state.snapshot()
    }

    pub async fn cancel_and_wait(&self, timeout: Duration) -> bool {
        let rx = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cancel) = state.active_cancel.as_ref() {
                cancel.cancel();
            }
            state.pending_approval = None;
            state.pending_approval_scope = None;
            state.approval_tx.take();
            state.active_done_rx.clone()
        };
        match rx {
            Some(mut waiter) => tokio::time::timeout(timeout, waiter.wait_for(|&done| done))
                .await
                .is_ok(),
            None => true,
        }
    }

    pub async fn reset_and_wait(
        &self,
        focused_app_id: Option<String>,
        timeout: Duration,
    ) -> Result<StudioAssistantSessionSnapshot, String> {
        if !self.cancel_and_wait(timeout).await {
            return Err(
                "Studio assistant turn is still cancelling; retry reset shortly".to_string(),
            );
        }
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.active_turn_id.is_some() || state.active_cancel.is_some() {
            return Err(
                "a Studio assistant turn started during reset; retry shortly".to_string(),
            );
        }
        state.status = StudioAssistantStatus::Idle;
        state.focused_app_id = focused_app_id;
        state.messages.clear();
        state.history.clear();
        state.streaming_text.clear();
        state.tool_activities.clear();
        state.pending_approval = None;
        state.pending_approval_scope = None;
        state.approval_tx = None;
        state.trusted_scopes.clear();
        state.last_snapshots.clear();
        state.last_started_job = None;
        state.error = None;
        Ok(state.snapshot())
    }
}

fn redact_text_with(redactor: &SecretRedactor, text: &str) -> String {
    redact_byok_token_patterns(&redactor.redact(text))
}

fn handle_studio_event(
    manager: &StudioAssistantManager,
    turn_id: &str,
    redactor: &SecretRedactor,
    event: StudioAssistantEvent,
) {
    enum PreparedEvent {
        Delta(String),
        Tool {
            tool_name: String,
            target_app_id: Option<String>,
            summary: String,
            is_error: bool,
        },
        StateMutated,
        StartedJob(StudioStartedJobRef),
        Snapshot(StudioAppSnapshotRef),
        Failed(String),
    }

    // Perform all redaction outside `manager.inner.lock()` with zero disk/DPAPI I/O.
    let prepared = match event {
        StudioAssistantEvent::AiTextDelta { delta } => {
            PreparedEvent::Delta(redact_text_with(redactor, &delta))
        }
        StudioAssistantEvent::ToolActivity {
            tool_name,
            target_app_id,
            summary,
            is_error,
        } => PreparedEvent::Tool {
            tool_name,
            target_app_id,
            summary: redact_text_with(redactor, &summary),
            is_error,
        },
        StudioAssistantEvent::StateMutated => PreparedEvent::StateMutated,
        StudioAssistantEvent::StartedJob { job } => PreparedEvent::StartedJob(job),
        StudioAssistantEvent::SnapshotCommitted { app_id, snapshot } => {
            PreparedEvent::Snapshot(StudioAppSnapshotRef { app_id, snapshot })
        }
        StudioAssistantEvent::TurnFailed { message } => {
            PreparedEvent::Failed(redact_text_with(redactor, &message))
        }
        // `StudioAssistantPrompter::request_scoped_approval` atomically checks
        // `trusted_scopes` before setting `pending_approval` and `AwaitingApproval`.
        StudioAssistantEvent::ApprovalRequested { .. }
        | StudioAssistantEvent::TurnCompleted { .. }
        | StudioAssistantEvent::TurnCancelled => return,
    };

    let mut state = manager
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.active_turn_id.as_deref() != Some(turn_id) {
        return;
    }
    match prepared {
        PreparedEvent::Delta(safe) => {
            state.streaming_text.push_str(&safe);
        }
        PreparedEvent::Tool {
            tool_name,
            target_app_id,
            summary,
            is_error,
        } => {
            state.push_tool_activity(StudioToolActivityEntry {
                tool_name,
                target_app_id,
                summary,
                is_error,
                timestamp_ms: current_unix_ms(),
            });
        }
        PreparedEvent::StateMutated => {
            state.state_mutation_seq = state.state_mutation_seq.saturating_add(1);
        }
        PreparedEvent::StartedJob(job) => {
            state.last_started_job = Some(job);
        }
        PreparedEvent::Snapshot(snap_ref) => {
            state.last_snapshots.push(snap_ref);
        }
        PreparedEvent::Failed(message) => {
            state.error = Some(message);
        }
    }
}

struct StudioAssistantPrompter {
    manager: StudioAssistantManager,
    turn_id: String,
    cancel: CancellationToken,
}

#[async_trait]
impl StudioScopedApprovalPrompter for StudioAssistantPrompter {
    async fn request_scoped_approval(
        &self,
        scope_key: &str,
        req: ApprovalRequest,
    ) -> Result<ApprovalDecision, AgentError> {
        if self.cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        let trust_allowed = req.allow_trust_session && is_trust_session_allowed(&req.action_kind);
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self
                .manager
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.active_turn_id.as_deref() != Some(self.turn_id.as_str())
                || self.cancel.is_cancelled()
            {
                return Err(AgentError::Cancelled);
            }
            if trust_allowed && state.trusted_scopes.contains(scope_key) {
                return Ok(ApprovalDecision::AllowOnce);
            }
            state.pending_approval = Some(req);
            state.pending_approval_scope = Some(scope_key.to_string());
            state.approval_tx = Some(tx);
            state.status = StudioAssistantStatus::AwaitingApproval;
        }

        let res = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(AgentError::Cancelled),
            recv = rx => recv.map_err(|_| AgentError::Cancelled),
        };

        let mut state = self
            .manager
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.active_turn_id.as_deref() == Some(self.turn_id.as_str()) {
            state.pending_approval = None;
            state.pending_approval_scope = None;
            state.approval_tx.take();
            if state.status == StudioAssistantStatus::AwaitingApproval {
                state.status = StudioAssistantStatus::Running;
            }
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_req(id: &str, action_kind: &str, allow_trust_session: bool) -> ApprovalRequest {
        ApprovalRequest {
            id: id.into(),
            app_id: "demo-app".into(),
            action_kind: action_kind.into(),
            title_zh: "确认".into(),
            title_en: "Confirm".into(),
            summary_zh: "摘要".into(),
            summary_en: "Summary".into(),
            impact_zh: "影响".into(),
            impact_en: "Impact".into(),
            raw_command: "cmd".into(),
            allow_trust_session,
        }
    }

    #[tokio::test]
    async fn scoped_trust_session_respects_allow_trust_session_and_clears_on_reset() {
        let manager = StudioAssistantManager::new();
        let cancel = CancellationToken::new();
        {
            let mut state = manager.inner.lock().unwrap();
            state.active_turn_id = Some("turn-1".into());
            state.active_cancel = Some(cancel.clone());
            state.status = StudioAssistantStatus::Running;
        }

        let prompter = StudioAssistantPrompter {
            manager: manager.clone(),
            turn_id: "turn-1".into(),
            cancel: cancel.clone(),
        };

        // 1. Non-trustable action_kind (`uninstall_app`) must NOT insert into `trusted_scopes`.
        let req_uninst = make_req("a1", "uninstall_app", false);
        let wait_uninst = tokio::spawn({
            let m = manager.clone();
            async move {
                loop {
                    if let Some(p) = m.pending_approval() {
                        m.respond_approval(&p.id, ApprovalDecision::TrustSession)
                            .unwrap();
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        });
        let dec = prompter
            .request_scoped_approval("host:uninstall", req_uninst)
            .await
            .unwrap();
        assert_eq!(dec, ApprovalDecision::TrustSession);
        wait_uninst.await.unwrap();
        assert!(manager.inner.lock().unwrap().trusted_scopes.is_empty());

        // 2. Trustable scope (`sandbox:demo-app:write`) inserts and auto-allows later requests.
        let req_write = make_req("a2", "sandbox_write_file", true);
        let wait_write = tokio::spawn({
            let m = manager.clone();
            async move {
                loop {
                    if let Some(p) = m.pending_approval() {
                        m.respond_approval(&p.id, ApprovalDecision::TrustSession)
                            .unwrap();
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        });
        prompter
            .request_scoped_approval("sandbox:demo-app:write", req_write)
            .await
            .unwrap();
        wait_write.await.unwrap();
        assert!(manager
            .inner
            .lock()
            .unwrap()
            .trusted_scopes
            .contains("sandbox:demo-app:write"));

        let auto_dec = prompter
            .request_scoped_approval(
                "sandbox:demo-app:write",
                make_req("a3", "sandbox_patch_file", true),
            )
            .await
            .unwrap();
        assert_eq!(auto_dec, ApprovalDecision::AllowOnce);

        // Even if a scope is in `trusted_scopes`, a request with `allow_trust_session == false`
        // (or a non-trustable `action_kind`) must NOT be auto-allowed.
        let wait_non_trust = tokio::spawn({
            let m = manager.clone();
            async move {
                loop {
                    if let Some(p) = m.pending_approval() {
                        m.respond_approval(&p.id, ApprovalDecision::Deny).unwrap();
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        });
        let denied = prompter
            .request_scoped_approval(
                "sandbox:demo-app:write",
                make_req("a4", "manifest_start_change", false),
            )
            .await
            .unwrap();
        assert_eq!(denied, ApprovalDecision::Deny);
        wait_non_trust.await.unwrap();

        // 3. Reset clears `trusted_scopes` and session data.
        {
            let mut state = manager.inner.lock().unwrap();
            state.active_turn_id = None;
            state.active_cancel = None;
            state.status = StudioAssistantStatus::Idle;
        }
        let reset = manager
            .reset_and_wait(Some("demo-app".into()), Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(reset.status, StudioAssistantStatus::Idle);
        assert_eq!(reset.focused_app_id.as_deref(), Some("demo-app"));
        assert!(manager.inner.lock().unwrap().trusted_scopes.is_empty());
    }
}
