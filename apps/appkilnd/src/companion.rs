use crate::app_runner::{ManagedAppSupervisor, ServeMode};
use crate::window_hub::current_unix_ms;
use async_trait::async_trait;
use kiln_agent::{
    AgentError, ApprovalDecision, ApprovalPrompter, ApprovalRequest, ChatMessage, ContentPart,
    CustomizationTurnRequest, CustomizerConfig, CustomizerDeps, CustomizerEvent,
    CustomizerEventSink, CustomizerOrchestrator, LlmProvider, Role,
};
use kiln_core::{AppKind, KilnManifest, KilnRoot, Settings};
use kiln_sandbox::{SandboxDriver, WinUserlandSandbox};
use kiln_snapshot::{DataBackupResult, SnapshotInfo};
use kiln_window::{BrowserErrorEntry, PickedElementInfo};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_CHAT_MESSAGES: usize = 200;
const MAX_TOOL_ACTIVITIES: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompanionStatus {
    Idle,
    Running,
    AwaitingApproval,
    Rebuilding,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompanionChatMessage {
    pub id: String,
    pub role: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picked_element: Option<PickedElementInfo>,
    #[serde(default)]
    pub has_screenshot: bool,
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolActivityEntry {
    pub tool_name: String,
    pub summary: String,
    pub is_error: bool,
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct CompanionSessionSnapshot {
    pub app_id: String,
    pub app_name: String,
    pub kind: AppKind,
    pub serve_mode: ServeMode,
    pub status: CompanionStatus,
    pub messages: Vec<CompanionChatMessage>,
    pub streaming_text: String,
    pub tool_activities: Vec<ToolActivityEntry>,
    pub pending_approval: Option<ApprovalRequest>,
    pub picked_element: Option<PickedElementInfo>,
    pub browser_errors: Vec<BrowserErrorEntry>,
    pub last_backup: Option<DataBackupResult>,
    pub last_snapshot: Option<SnapshotInfo>,
    pub rebuild_warning: Option<String>,
    pub error: Option<String>,
    pub has_uncommitted_edits: bool,
}

pub struct CloseSessionPlan {
    pub should_rebuild: bool,
    pub active_done_rx: Option<watch::Receiver<bool>>,
}

pub struct StartCompanionTurnParams {
    pub root: KilnRoot,
    pub settings: Settings,
    pub manifest: KilnManifest,
    pub extra_env: HashMap<String, String>,
    pub driver: Arc<WinUserlandSandbox>,
    pub git_exe: PathBuf,
    pub provider: Arc<dyn LlmProvider>,
    pub supervisor: Arc<ManagedAppSupervisor>,
    pub app_id: String,
    pub app_name: String,
    pub serve_mode: ServeMode,
    pub prompt: String,
    pub screenshot_png_base64: Option<String>,
    pub picked_element: Option<PickedElementInfo>,
    pub recent_backend_logs: Vec<String>,
    pub recent_browser_errors: Vec<BrowserErrorEntry>,
    pub ui_language: String,
}

struct CompanionSessionEntry {
    app_id: String,
    app_name: String,
    kind: AppKind,
    serve_mode: ServeMode,
    status: CompanionStatus,
    messages: Vec<CompanionChatMessage>,
    history: Vec<ChatMessage>,
    streaming_text: String,
    tool_activities: Vec<ToolActivityEntry>,
    pending_approval: Option<ApprovalRequest>,
    approval_tx: Option<oneshot::Sender<ApprovalDecision>>,
    active_cancel: Option<CancellationToken>,
    active_turn_id: Option<String>,
    active_done_rx: Option<watch::Receiver<bool>>,
    picked_element: Option<PickedElementInfo>,
    last_backup: Option<DataBackupResult>,
    last_snapshot: Option<SnapshotInfo>,
    rebuild_warning: Option<String>,
    error: Option<String>,
    uncommitted_created_paths: Vec<PathBuf>,
    was_upgraded_from_static: bool,
    has_modifications_in_session: bool,
}

impl CompanionSessionEntry {
    fn new(
        app_id: String,
        app_name: String,
        kind: AppKind,
        serve_mode: ServeMode,
        upgraded_from_static: bool,
        picked_element: Option<PickedElementInfo>,
    ) -> Self {
        Self {
            app_id,
            app_name,
            kind,
            serve_mode,
            status: CompanionStatus::Idle,
            messages: Vec::new(),
            history: Vec::new(),
            streaming_text: String::new(),
            tool_activities: Vec::new(),
            pending_approval: None,
            approval_tx: None,
            active_cancel: None,
            active_turn_id: None,
            active_done_rx: None,
            picked_element,
            last_backup: None,
            last_snapshot: None,
            rebuild_warning: None,
            error: None,
            uncommitted_created_paths: Vec::new(),
            was_upgraded_from_static: upgraded_from_static,
            has_modifications_in_session: false,
        }
    }

    fn snapshot(&self, browser_errors: Vec<BrowserErrorEntry>) -> CompanionSessionSnapshot {
        CompanionSessionSnapshot {
            app_id: self.app_id.clone(),
            app_name: self.app_name.clone(),
            kind: self.kind,
            serve_mode: self.serve_mode,
            status: self.status,
            messages: self.messages.clone(),
            streaming_text: self.streaming_text.clone(),
            tool_activities: self.tool_activities.clone(),
            pending_approval: self.pending_approval.clone(),
            picked_element: self.picked_element.clone(),
            browser_errors,
            last_backup: self.last_backup.clone(),
            last_snapshot: self.last_snapshot.clone(),
            rebuild_warning: self.rebuild_warning.clone(),
            error: self.error.clone(),
            has_uncommitted_edits: !self.uncommitted_created_paths.is_empty(),
        }
    }

    fn push_message(&mut self, msg: CompanionChatMessage) {
        if self.messages.len() >= MAX_CHAT_MESSAGES {
            let overflow = self.messages.len() + 1 - MAX_CHAT_MESSAGES;
            self.messages.drain(..overflow);
        }
        self.messages.push(msg);
    }

    fn push_tool_activity(&mut self, entry: ToolActivityEntry) {
        if self.tool_activities.len() >= MAX_TOOL_ACTIVITIES {
            let overflow = self.tool_activities.len() + 1 - MAX_TOOL_ACTIVITIES;
            self.tool_activities.drain(..overflow);
        }
        self.tool_activities.push(entry);
    }

    fn merge_uncommitted_paths(&mut self, paths: Vec<PathBuf>) {
        for path in paths {
            if !self.uncommitted_created_paths.contains(&path) {
                self.uncommitted_created_paths.push(path);
            }
        }
    }
}

#[derive(Clone, Default)]
pub struct CompanionSessionManager {
    sessions: Arc<StdMutex<HashMap<String, CompanionSessionEntry>>>,
}

impl CompanionSessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_active_sessions(&self) -> bool {
        !self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_session(
        &self,
        app_id: &str,
        app_name: &str,
        kind: AppKind,
        serve_mode: ServeMode,
        upgraded_from_static: bool,
        browser_errors: Vec<BrowserErrorEntry>,
        latest_picked: Option<PickedElementInfo>,
    ) -> CompanionSessionSnapshot {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = sessions.entry(app_id.to_string()).or_insert_with(|| {
            CompanionSessionEntry::new(
                app_id.to_string(),
                app_name.to_string(),
                kind,
                serve_mode,
                upgraded_from_static,
                latest_picked.clone(),
            )
        });
        entry.app_name = app_name.to_string();
        entry.kind = kind;
        entry.serve_mode = serve_mode;
        entry.was_upgraded_from_static |= upgraded_from_static;
        if entry.picked_element.is_none() {
            entry.picked_element = latest_picked;
        }
        entry.snapshot(browser_errors)
    }

    pub fn get_session(
        &self,
        app_id: &str,
        app_name: &str,
        kind: AppKind,
        serve_mode: ServeMode,
        browser_errors: Vec<BrowserErrorEntry>,
        latest_picked: Option<PickedElementInfo>,
    ) -> CompanionSessionSnapshot {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = sessions.get_mut(app_id) {
            entry.app_name = app_name.to_string();
            entry.kind = kind;
            entry.serve_mode = serve_mode;
            if entry.picked_element.is_none() && latest_picked.is_some() {
                entry.picked_element = latest_picked;
            }
            return entry.snapshot(browser_errors);
        }
        CompanionSessionEntry::new(
            app_id.to_string(),
            app_name.to_string(),
            kind,
            serve_mode,
            false,
            latest_picked,
        )
        .snapshot(browser_errors)
    }

    pub fn set_picked_element(&self, app_id: &str, element: PickedElementInfo) {
        if let Some(entry) = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(app_id)
        {
            entry.picked_element = Some(element);
        }
    }

    pub fn set_serve_mode(&self, app_id: &str, serve_mode: ServeMode) {
        if let Some(entry) = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(app_id)
        {
            entry.serve_mode = serve_mode;
        }
    }

    pub fn set_rebuild_warning(&self, app_id: &str, warning: Option<String>) {
        if let Some(entry) = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(app_id)
        {
            entry.rebuild_warning = warning;
        }
    }

    pub fn begin_close(&self, app_id: &str) -> Option<CloseSessionPlan> {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = sessions.get_mut(app_id)?;
        let should_rebuild = entry.was_upgraded_from_static || entry.has_modifications_in_session;
        entry.status = CompanionStatus::Rebuilding;
        if let Some(cancel) = entry.active_cancel.take() {
            cancel.cancel();
        }
        entry.pending_approval = None;
        entry.approval_tx.take();
        let active_done_rx = entry.active_done_rx.clone();
        Some(CloseSessionPlan {
            should_rebuild,
            active_done_rx,
        })
    }

    pub fn finish_close(&self, app_id: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(app_id);
    }

    pub fn remove_session(&self, app_id: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(app_id);
    }

    pub fn get_uncommitted_paths(&self, app_id: &str) -> Vec<PathBuf> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(app_id)
            .map(|e| e.uncommitted_created_paths.clone())
            .unwrap_or_default()
    }

    pub fn clear_uncommitted_paths(&self, app_id: &str) {
        if let Some(entry) = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(app_id)
        {
            entry.uncommitted_created_paths.clear();
            entry.has_modifications_in_session = false;
            entry.error = None;
            entry.rebuild_warning = None;
        }
    }

    pub fn start_turn(&self, params: StartCompanionTurnParams) -> Result<String, String> {
        let sandbox_dir = params
            .root
            .try_sandbox_dir(&params.app_id)
            .map_err(|e| e.to_string())?;
        let turn_id = Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        let (done_tx, done_rx) = watch::channel(false);

        let safe_prompt = params
            .supervisor
            .redact_text(&params.root, &params.app_id, &params.prompt);
        let has_screenshot = params
            .screenshot_png_base64
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

        let conversation_history = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let entry = sessions
                .entry(params.app_id.clone())
                .or_insert_with(|| {
                    CompanionSessionEntry::new(
                        params.app_id.clone(),
                        params.app_name.clone(),
                        params.manifest.kind,
                        params.serve_mode,
                        false,
                        params.picked_element.clone(),
                    )
                });
            if entry.active_cancel.is_some() {
                return Err(format!(
                    "a Companion turn is already running for app '{}'",
                    params.app_id
                ));
            }
            entry.app_name = params.app_name.clone();
            entry.kind = params.manifest.kind;
            entry.serve_mode = params.serve_mode;
            if params.picked_element.is_some() {
                entry.picked_element = params.picked_element.clone();
            }
            let history = entry.history.clone();
            entry.push_message(CompanionChatMessage {
                id: Uuid::new_v4().to_string(),
                role: "user".into(),
                text: safe_prompt.clone(),
                picked_element: params.picked_element.clone(),
                has_screenshot,
                timestamp_ms: current_unix_ms(),
            });
            entry.streaming_text.clear();
            entry.error = None;
            entry.pending_approval = None;
            entry.approval_tx = None;
            entry.status = CompanionStatus::Running;
            entry.active_cancel = Some(cancel.clone());
            entry.active_turn_id = Some(turn_id.clone());
            entry.active_done_rx = Some(done_rx);
            history
        };

        let manager = self.clone();
        let task_app_id = params.app_id.clone();
        let task_turn_id = turn_id.clone();
        let task_cancel = cancel.clone();
        let redactor = params
            .supervisor
            .build_redactor_for_app(&params.root, &params.app_id);

        tokio::spawn(async move {
            let approval_prompter = Arc::new(CompanionApprovalPrompter {
                manager: manager.clone(),
                app_id: task_app_id.clone(),
                turn_id: task_turn_id.clone(),
                cancel: task_cancel.clone(),
            });

            let sink_manager = manager.clone();
            let sink_app_id = task_app_id.clone();
            let sink_turn_id = task_turn_id.clone();
            let sink_supervisor = Arc::clone(&params.supervisor);
            let sink_root = params.root.clone();
            let event_sink: CustomizerEventSink = Arc::new(move |event| {
                handle_customizer_event(
                    &sink_manager,
                    &sink_app_id,
                    &sink_turn_id,
                    &sink_supervisor,
                    &sink_root,
                    event,
                );
            });

            let driver_dyn: Arc<dyn SandboxDriver> = params.driver;
            let orchestrator = CustomizerOrchestrator::new(CustomizerDeps {
                app_id: task_app_id.clone(),
                sandbox_dir,
                manifest: params.manifest,
                settings: params.settings,
                extra_env: params.extra_env,
                driver: driver_dyn,
                git_exe: params.git_exe,
                provider: params.provider,
                approval_prompter,
                redactor,
                config: CustomizerConfig::default(),
                event_sink: Some(event_sink),
            });

            let turn_req = CustomizationTurnRequest {
                user_prompt: safe_prompt.clone(),
                screenshot_png_base64: params.screenshot_png_base64,
                picked_element: params.picked_element,
                recent_backend_logs: params.recent_backend_logs,
                recent_browser_errors: params.recent_browser_errors,
                conversation_history,
                ui_language: params.ui_language,
            };

            let result = orchestrator.run_turn(turn_req, task_cancel).await;
            let mut sessions = manager
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(entry) = sessions.get_mut(&task_app_id) {
                if entry.active_turn_id.as_deref() == Some(task_turn_id.as_str()) {
                    entry.active_cancel = None;
                    entry.active_turn_id = None;
                    entry.active_done_rx = None;
                    entry.pending_approval = None;
                    entry.approval_tx.take();
                }
                match result {
                    Ok(outcome) => {
                        let assistant_text = params.supervisor.redact_text(
                            &params.root,
                            &task_app_id,
                            &outcome.assistant_text,
                        );
                        entry.history.push(ChatMessage {
                            role: Role::User,
                            parts: vec![ContentPart::Text(safe_prompt)],
                        });
                        if !assistant_text.is_empty() {
                            entry.history.push(ChatMessage {
                                role: Role::Assistant,
                                parts: vec![ContentPart::Text(assistant_text.clone())],
                            });
                            entry.push_message(CompanionChatMessage {
                                id: Uuid::new_v4().to_string(),
                                role: "assistant".into(),
                                text: assistant_text,
                                picked_element: None,
                                has_screenshot: false,
                                timestamp_ms: current_unix_ms(),
                            });
                        }
                        if outcome.snapshot.is_some() {
                            entry.has_modifications_in_session = true;
                            entry.last_snapshot = outcome.snapshot;
                            entry.uncommitted_created_paths.clear();
                        }
                        if outcome.data_backup.is_some() {
                            entry.last_backup = outcome.data_backup;
                        }
                        entry.streaming_text.clear();
                        entry.error = None;
                        if entry.status != CompanionStatus::Rebuilding {
                            entry.status = CompanionStatus::Idle;
                        }
                    }
                    Err(turn_err) => {
                        entry.merge_uncommitted_paths(turn_err.created_paths);
                        if turn_err.has_written_files {
                            entry.has_modifications_in_session = true;
                        }
                        entry.streaming_text.clear();
                        if matches!(turn_err.error, AgentError::Cancelled) {
                            if entry.status != CompanionStatus::Rebuilding {
                                entry.status = CompanionStatus::Idle;
                            }
                        } else {
                            let scrubbed = params.supervisor.redact_text(
                                &params.root,
                                &task_app_id,
                                &turn_err.error.to_string(),
                            );
                            entry.error = Some(scrubbed);
                            if entry.status != CompanionStatus::Rebuilding {
                                entry.status = CompanionStatus::Error;
                            }
                        }
                    }
                }
            }
            let _ = done_tx.send(true);
        });

        Ok(turn_id)
    }

    pub fn respond_approval(
        &self,
        app_id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), String> {
        let tx = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let entry = sessions
                .get_mut(app_id)
                .ok_or_else(|| format!("Companion session not found for app '{app_id}'"))?;
            let Some(pending) = entry.pending_approval.as_ref() else {
                return Err(format!(
                    "Companion session for '{app_id}' has no pending approval"
                ));
            };
            if pending.id != approval_id {
                return Err(format!(
                    "approval_id mismatch: expected '{}', got '{approval_id}'",
                    pending.id
                ));
            }
            entry.pending_approval = None;
            entry.status = CompanionStatus::Running;
            entry.approval_tx.take().ok_or_else(|| {
                format!("approval channel already consumed for app '{app_id}'")
            })?
        };
        tx.send(decision)
            .map_err(|_| format!("Companion turn for '{app_id}' is no longer waiting for approval"))
    }

    pub fn cancel_turn(&self, app_id: &str) -> Result<(), String> {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(entry) = sessions.get_mut(app_id) else {
            return Ok(());
        };
        if let Some(cancel) = entry.active_cancel.take() {
            cancel.cancel();
        }
        entry.pending_approval = None;
        entry.approval_tx.take();
        Ok(())
    }

    pub async fn cancel_and_wait(&self, app_id: &str, timeout: Duration) -> bool {
        let rx = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(entry) = sessions.get_mut(app_id) else {
                return true;
            };
            if let Some(cancel) = entry.active_cancel.take() {
                cancel.cancel();
            }
            entry.pending_approval = None;
            entry.approval_tx.take();
            entry.active_done_rx.clone()
        };
        match rx {
            Some(mut waiter) => tokio::time::timeout(timeout, waiter.wait_for(|&done| done))
                .await
                .is_ok(),
            None => true,
        }
    }

    pub async fn cancel_all_and_wait(&self, timeout: Duration) {
        let waiters: Vec<watch::Receiver<bool>> = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut out = Vec::new();
            for entry in sessions.values_mut() {
                if let Some(cancel) = entry.active_cancel.take() {
                    cancel.cancel();
                }
                entry.pending_approval = None;
                entry.approval_tx.take();
                if let Some(rx) = entry.active_done_rx.clone() {
                    out.push(rx);
                }
            }
            out
        };
        if waiters.is_empty() {
            return;
        }
        let _ = tokio::time::timeout(timeout, async {
            for mut rx in waiters {
                let _ = rx.wait_for(|&done| done).await;
            }
        })
        .await;
    }
}

fn handle_customizer_event(
    manager: &CompanionSessionManager,
    app_id: &str,
    turn_id: &str,
    supervisor: &ManagedAppSupervisor,
    root: &KilnRoot,
    event: CustomizerEvent,
) {
    let mut sessions = manager
        .sessions
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(entry) = sessions.get_mut(app_id) else {
        return;
    };
    if entry.active_turn_id.as_deref() != Some(turn_id) {
        return;
    }
    match event {
        CustomizerEvent::AiTextDelta { delta } => {
            let safe = supervisor.redact_text(root, app_id, &delta);
            entry.streaming_text.push_str(&safe);
        }
        CustomizerEvent::ToolActivity {
            tool_name,
            summary,
            is_error,
        } => {
            let safe = supervisor.redact_text(root, app_id, &summary);
            entry.push_tool_activity(ToolActivityEntry {
                tool_name,
                summary: safe,
                is_error,
                timestamp_ms: current_unix_ms(),
            });
        }
        CustomizerEvent::ApprovalRequested { request } => {
            entry.pending_approval = Some(request);
            entry.status = CompanionStatus::AwaitingApproval;
        }
        CustomizerEvent::PreWriteBackup { result } => {
            entry.last_backup = Some(result);
        }
        CustomizerEvent::SnapshotCommitted { snapshot } => {
            entry.last_snapshot = Some(snapshot);
            entry.has_modifications_in_session = true;
        }
        CustomizerEvent::TurnFailed { message } => {
            entry.error = Some(supervisor.redact_text(root, app_id, &message));
        }
        CustomizerEvent::TurnCompleted { .. } | CustomizerEvent::TurnCancelled => {}
    }
}

struct CompanionApprovalPrompter {
    manager: CompanionSessionManager,
    app_id: String,
    turn_id: String,
    cancel: CancellationToken,
}

#[async_trait]
impl ApprovalPrompter for CompanionApprovalPrompter {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError> {
        if self.cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut sessions = self
                .manager
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(entry) = sessions.get_mut(&self.app_id) else {
                return Err(AgentError::Cancelled);
            };
            if entry.active_turn_id.as_deref() != Some(self.turn_id.as_str())
                || self.cancel.is_cancelled()
            {
                return Err(AgentError::Cancelled);
            }
            entry.pending_approval = Some(req);
            entry.approval_tx = Some(tx);
            entry.status = CompanionStatus::AwaitingApproval;
        }

        let res = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(AgentError::Cancelled),
            recv = rx => recv.map_err(|_| AgentError::Cancelled),
        };

        let mut sessions = self
            .manager
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = sessions.get_mut(&self.app_id) {
            if entry.active_turn_id.as_deref() == Some(self.turn_id.as_str()) {
                entry.pending_approval = None;
                entry.approval_tx.take();
                if entry.status == CompanionStatus::AwaitingApproval {
                    entry.status = CompanionStatus::Running;
                }
            }
        }
        res
    }
}
