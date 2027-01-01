use crate::app_runner::{redact_byok_token_patterns, ManagedAppSupervisor, ServeMode};
use crate::window_hub::current_unix_ms;
use async_trait::async_trait;
use fictil_agent::{
    AgentError, ApprovalDecision, ApprovalPrompter, ApprovalRequest, ChatMessage, ContentPart,
    CustomizationTurnRequest, CustomizerConfig, CustomizerDeps, CustomizerEvent,
    CustomizerEventSink, CustomizerOrchestrator, LlmProvider, Role,
};
use fictil_core::{AppKind, FictilManifest, FictilRoot, SecretRedactor, Settings};
use fictil_sandbox::{SandboxDriver, WinUserlandSandbox};
use fictil_snapshot::{DataBackupResult, SnapshotInfo};
use fictil_window::{BrowserErrorEntry, PickedElementInfo};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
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
pub struct CompanionPendingApproval {
    pub app_id: String,
    pub approval: ApprovalRequest,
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
    pub root: FictilRoot,
    pub settings: Settings,
    pub manifest: FictilManifest,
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
    has_uncommitted_writes: bool,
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
            has_uncommitted_writes: false,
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
            has_uncommitted_edits: self.has_uncommitted_writes
                || !self.uncommitted_created_paths.is_empty(),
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

pub struct MaintenanceGuard {
    maintenance_apps: Arc<StdMutex<HashSet<String>>>,
    app_id: String,
}

impl MaintenanceGuard {
    pub fn app_id(&self) -> &str {
        &self.app_id
    }
}

impl Drop for MaintenanceGuard {
    fn drop(&mut self) {
        self.maintenance_apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.app_id);
    }
}

#[derive(Clone, Default)]
pub struct CompanionSessionManager {
    sessions: Arc<StdMutex<HashMap<String, CompanionSessionEntry>>>,
    maintenance_apps: Arc<StdMutex<HashSet<String>>>,
}

impl CompanionSessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_maintenance(&self, app_id: &str) -> Result<MaintenanceGuard, String> {
        let mut maint = self
            .maintenance_apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !maint.insert(app_id.to_string()) {
            return Err(format!(
                "app '{app_id}' is already undergoing maintenance or rollback"
            ));
        }
        Ok(MaintenanceGuard {
            maintenance_apps: Arc::clone(&self.maintenance_apps),
            app_id: app_id.to_string(),
        })
    }

    pub fn is_in_maintenance(&self, app_id: &str) -> bool {
        self.maintenance_apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(app_id)
    }

    pub fn is_rebuilding(&self, app_id: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(app_id)
            .is_some_and(|e| e.status == CompanionStatus::Rebuilding)
    }

    pub fn has_active_sessions(&self) -> bool {
        !self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }

    pub fn has_active_activity(&self) -> bool {
        if !self
            .maintenance_apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
        {
            return true;
        }
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .any(|entry| {
                entry.active_turn_id.is_some()
                    || entry.active_cancel.is_some()
                    || matches!(
                        entry.status,
                        CompanionStatus::Running
                            | CompanionStatus::AwaitingApproval
                            | CompanionStatus::Rebuilding
                    )
            })
    }

    pub fn has_active_turn_for_app(&self, app_id: &str) -> bool {
        if self
            .maintenance_apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(app_id)
        {
            return true;
        }
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(app_id)
            .is_some_and(|entry| {
                entry.active_turn_id.is_some()
                    || entry.active_cancel.is_some()
                    || matches!(
                        entry.status,
                        CompanionStatus::Running
                            | CompanionStatus::AwaitingApproval
                            | CompanionStatus::Rebuilding
                    )
            })
    }

    pub fn has_session(&self, app_id: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(app_id)
    }

    pub fn list_pending_approvals(&self) -> Vec<CompanionPendingApproval> {
        let mut out: Vec<CompanionPendingApproval> = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .filter_map(|entry| {
                entry
                    .pending_approval
                    .clone()
                    .map(|approval| CompanionPendingApproval {
                        app_id: entry.app_id.clone(),
                        approval,
                    })
            })
            .collect();
        out.sort_by(|a, b| a.app_id.cmp(&b.app_id));
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_session_under_guard(
        &self,
        guard: &MaintenanceGuard,
        supervisor: &ManagedAppSupervisor,
        app_id: &str,
        app_name: &str,
        kind: AppKind,
        serve_mode: ServeMode,
        upgraded_from_static: bool,
        browser_errors: Vec<BrowserErrorEntry>,
        latest_picked: Option<PickedElementInfo>,
    ) -> Result<CompanionSessionSnapshot, String> {
        if guard.app_id() != app_id {
            return Err(format!(
                "maintenance guard mismatch: expected '{}', got '{app_id}'",
                guard.app_id()
            ));
        }
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if supervisor.is_deleting(app_id) {
            return Err(format!(
                "cannot open Companion session while app '{app_id}' is being deleted"
            ));
        }
        if matches!(sessions.get(app_id), Some(e) if e.status == CompanionStatus::Rebuilding) {
            return Err(format!(
                "cannot open Companion session while app '{app_id}' is closing or rebuilding"
            ));
        }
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
        Ok(entry.snapshot(browser_errors))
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

    pub fn begin_close(
        &self,
        app_id: &str,
    ) -> Result<Option<(CloseSessionPlan, MaintenanceGuard)>, String> {
        let guard = self.begin_maintenance(app_id)?;
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(entry) = sessions.get_mut(app_id) else {
            return Ok(None);
        };
        let should_rebuild = entry.was_upgraded_from_static || entry.has_modifications_in_session;
        entry.status = CompanionStatus::Rebuilding;
        // Cancel in place without clearing `active_cancel` / `active_turn_id` / `active_done_rx`
        // until the spawned turn task finishes unwinding.
        if let Some(cancel) = entry.active_cancel.as_ref() {
            cancel.cancel();
        }
        entry.pending_approval = None;
        entry.approval_tx.take();
        let active_done_rx = entry.active_done_rx.clone();
        Ok(Some((
            CloseSessionPlan {
                should_rebuild,
                active_done_rx,
            },
            guard,
        )))
    }

    pub fn abort_close_rebuilding(&self, app_id: &str) {
        if let Some(entry) = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(app_id)
        {
            if entry.status == CompanionStatus::Rebuilding {
                entry.status = if entry.active_turn_id.is_some() {
                    CompanionStatus::Running
                } else {
                    CompanionStatus::Idle
                };
            }
        }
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
            entry.has_uncommitted_writes = false;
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

        let redactor = Arc::new(
            params
                .supervisor
                .build_redactor_for_app(&params.root, &params.app_id),
        );
        let safe_prompt = redact_text_with(&redactor, &params.prompt);
        let has_screenshot = params
            .screenshot_png_base64
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

        let conversation_history = {
            let maint = self
                .maintenance_apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if maint.contains(&params.app_id) {
                return Err(format!(
                    "app '{}' is currently rolling back; retry shortly",
                    params.app_id
                ));
            }
            if params.supervisor.is_deleting(&params.app_id) {
                return Err(format!("app '{}' is being deleted", params.app_id));
            }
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
            if entry.status == CompanionStatus::Rebuilding {
                return Err(format!(
                    "Companion session for '{}' is closing or rebuilding",
                    params.app_id
                ));
            }
            if entry.active_turn_id.is_some() || entry.active_cancel.is_some() {
                return Err(format!(
                    "a Companion turn is already running or cancelling for app '{}'",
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
        let task_redactor = Arc::clone(&redactor);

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
            let sink_redactor = Arc::clone(&redactor);
            let event_sink: CustomizerEventSink = Arc::new(move |event| {
                handle_customizer_event(
                    &sink_manager,
                    &sink_app_id,
                    &sink_turn_id,
                    &sink_redactor,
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
                redactor: (*redactor).clone(),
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
            // Pre-redact outside `sessions.lock()` so no heavy work runs under the mutex.
            let scrubbed_ok_text = result
                .as_ref()
                .ok()
                .map(|o| redact_text_with(&task_redactor, &o.assistant_text));
            let scrubbed_err_text = result
                .as_ref()
                .err()
                .filter(|e| !matches!(e.error, AgentError::Cancelled))
                .map(|e| redact_text_with(&task_redactor, &e.error.to_string()));

            let mut sessions = manager
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(entry) = sessions.get_mut(&task_app_id) {
                let is_current_turn =
                    entry.active_turn_id.as_deref() == Some(task_turn_id.as_str());
                if is_current_turn {
                    entry.active_cancel = None;
                    entry.active_turn_id = None;
                    entry.active_done_rx = None;
                    entry.pending_approval = None;
                    entry.approval_tx.take();
                }
                match result {
                    Ok(outcome) => {
                        if is_current_turn {
                            let assistant_text = scrubbed_ok_text.unwrap_or_default();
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
                                entry.has_uncommitted_writes = false;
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
                    }
                    Err(turn_err) => {
                        if turn_err.has_written_files || !turn_err.created_paths.is_empty() {
                            entry.has_uncommitted_writes = true;
                            entry.has_modifications_in_session = true;
                        }
                        entry.merge_uncommitted_paths(turn_err.created_paths);
                        if is_current_turn {
                            entry.streaming_text.clear();
                            if matches!(turn_err.error, AgentError::Cancelled) {
                                if entry.status != CompanionStatus::Rebuilding {
                                    entry.status = CompanionStatus::Idle;
                                }
                            } else {
                                entry.error = scrubbed_err_text;
                                if entry.status != CompanionStatus::Rebuilding {
                                    entry.status = CompanionStatus::Error;
                                }
                            }
                        }
                    }
                }
            }
            drop(sessions);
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
        if let Some(cancel) = entry.active_cancel.as_ref() {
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
            if let Some(cancel) = entry.active_cancel.as_ref() {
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
                if let Some(cancel) = entry.active_cancel.as_ref() {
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

fn redact_text_with(redactor: &SecretRedactor, text: &str) -> String {
    redact_byok_token_patterns(&redactor.redact(text))
}

fn handle_customizer_event(
    manager: &CompanionSessionManager,
    app_id: &str,
    turn_id: &str,
    redactor: &SecretRedactor,
    event: CustomizerEvent,
) {
    // Perform all redaction outside `manager.sessions.lock()` with zero disk/DPAPI I/O.
    enum RedactedEvent {
        Delta(String),
        Tool {
            tool_name: String,
            summary: String,
            is_error: bool,
        },
        Approval(ApprovalRequest),
        Backup(DataBackupResult),
        Snapshot(SnapshotInfo),
        Failed(String),
    }

    let prepared = match event {
        CustomizerEvent::AiTextDelta { delta } => {
            RedactedEvent::Delta(redact_text_with(redactor, &delta))
        }
        CustomizerEvent::ToolActivity {
            tool_name,
            summary,
            is_error,
        } => RedactedEvent::Tool {
            tool_name,
            summary: redact_text_with(redactor, &summary),
            is_error,
        },
        CustomizerEvent::ApprovalRequested { request } => RedactedEvent::Approval(request),
        CustomizerEvent::PreWriteBackup { result } => RedactedEvent::Backup(result),
        CustomizerEvent::SnapshotCommitted { snapshot } => RedactedEvent::Snapshot(snapshot),
        CustomizerEvent::TurnFailed { message } => {
            RedactedEvent::Failed(redact_text_with(redactor, &message))
        }
        CustomizerEvent::TurnCompleted { .. } | CustomizerEvent::TurnCancelled => return,
    };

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
    match prepared {
        RedactedEvent::Delta(safe) => {
            entry.streaming_text.push_str(&safe);
        }
        RedactedEvent::Tool {
            tool_name,
            summary,
            is_error,
        } => {
            entry.push_tool_activity(ToolActivityEntry {
                tool_name,
                summary,
                is_error,
                timestamp_ms: current_unix_ms(),
            });
        }
        RedactedEvent::Approval(request) => {
            entry.pending_approval = Some(request);
            entry.status = CompanionStatus::AwaitingApproval;
        }
        RedactedEvent::Backup(result) => {
            entry.last_backup = Some(result);
        }
        RedactedEvent::Snapshot(snapshot) => {
            entry.last_snapshot = Some(snapshot);
            entry.has_modifications_in_session = true;
            entry.has_uncommitted_writes = false;
        }
        RedactedEvent::Failed(message) => {
            entry.error = Some(message);
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_runner::GatewayHolder;
    use fictil_agent::{LlmRequest, LlmResponse, StreamSink, TokenUsage};
    use fictil_core::{AiProviderKind, FictilManifest};
    use fictil_gateway::GatewayServer;
    use fictil_sandbox::WinUserlandSandbox;

    #[derive(Debug)]
    struct DummyProvider;

    #[async_trait]
    impl LlmProvider for DummyProvider {
        fn provider_kind(&self) -> AiProviderKind {
            AiProviderKind::OpenAiCompatible
        }

        async fn stream_chat(
            &self,
            _request: LlmRequest,
            _sink: StreamSink,
            _cancel: CancellationToken,
        ) -> Result<LlmResponse, AgentError> {
            Ok(LlmResponse {
                text: String::new(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                stop_reason: None,
                replay_parts: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn cancel_turn_blocks_restart_until_done_and_maintenance_blocks_open_and_close() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let sandbox_dir = root.try_sandbox_dir("demo").unwrap();
        std::fs::create_dir_all(sandbox_dir.join("workspace")).unwrap();

        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let shutdown = CancellationToken::new();
        let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));
        let supervisor = Arc::new(ManagedAppSupervisor::new(
            Some(Arc::clone(&driver)),
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-unit-test".into(),
            shutdown.clone(),
        ));

        let manager = CompanionSessionManager::new();
        let cancel = CancellationToken::new();
        let (done_tx, done_rx) = watch::channel(false);
        {
            let mut sessions = manager.sessions.lock().unwrap();
            let mut entry = CompanionSessionEntry::new(
                "demo".into(),
                "Demo".into(),
                AppKind::Web,
                ServeMode::DevServer,
                false,
                None,
            );
            entry.status = CompanionStatus::Running;
            entry.active_cancel = Some(cancel.clone());
            entry.active_turn_id = Some("turn-1".into());
            entry.active_done_rx = Some(done_rx);
            sessions.insert("demo".into(), entry);
        }

        manager.cancel_turn("demo").unwrap();
        assert!(cancel.is_cancelled());

        let err = manager
            .start_turn(StartCompanionTurnParams {
                root: root.clone(),
                settings: Settings::default(),
                manifest: FictilManifest::sample_web("demo", "Demo"),
                extra_env: HashMap::new(),
                driver,
                git_exe: PathBuf::from("git"),
                provider: Arc::new(DummyProvider),
                supervisor: Arc::clone(&supervisor),
                app_id: "demo".into(),
                app_name: "Demo".into(),
                serve_mode: ServeMode::DevServer,
                prompt: "second turn".into(),
                screenshot_png_base64: None,
                picked_element: None,
                recent_backend_logs: Vec::new(),
                recent_browser_errors: Vec::new(),
                ui_language: "en".into(),
            })
            .unwrap_err();
        assert!(
            err.contains("already running or cancelling"),
            "unexpected error: {err}"
        );

        let guard = manager.begin_maintenance("demo").unwrap();
        assert!(manager.begin_maintenance("demo").is_err());
        assert!(manager.begin_close("demo").is_err());
        drop(guard);

        let _ = done_tx.send(true);
        let (plan, close_guard) = manager.begin_close("demo").unwrap().unwrap();
        assert!(plan.active_done_rx.is_some());
        // Holding close_guard keeps maintenance exclusive against overlapping open/rollback/delete.
        assert!(manager.begin_maintenance("demo").is_err());
        assert!(manager
            .open_session_under_guard(
                &close_guard,
                &supervisor,
                "demo",
                "Demo",
                AppKind::Web,
                ServeMode::DevServer,
                false,
                vec![],
                None,
            )
            .is_err());
        manager.finish_close("demo");
        drop(close_guard);

        // open_session_under_guard must reject when supervisor.is_deleting(app_id) is true
        // and must NOT insert an orphaned session.
        let del_guard = supervisor.begin_delete("orphan");
        let open_guard = manager.begin_maintenance("orphan").unwrap();
        let err = manager
            .open_session_under_guard(
                &open_guard,
                &supervisor,
                "orphan",
                "Orphan",
                AppKind::Web,
                ServeMode::DevServer,
                false,
                vec![],
                None,
            )
            .unwrap_err();
        assert!(err.contains("being deleted"), "unexpected error: {err}");
        assert!(!manager.has_active_sessions());
        drop(open_guard);
        drop(del_guard);

        // Once close_guard and delete_guard are released, maintenance is available again.
        assert!(manager.begin_maintenance("demo").is_ok());

        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }

    #[test]
    fn has_uncommitted_edits_tracks_patched_existing_files_without_created_paths() {
        let manager = CompanionSessionManager::new();
        {
            let mut sessions = manager.sessions.lock().unwrap();
            let mut entry = CompanionSessionEntry::new(
                "demo".into(),
                "Demo".into(),
                AppKind::Web,
                ServeMode::DevServer,
                false,
                None,
            );
            entry.has_uncommitted_writes = true;
            sessions.insert("demo".into(), entry);
        }

        let snap = manager.get_session("demo", "Demo", AppKind::Web, ServeMode::DevServer, vec![], None);
        assert!(snap.has_uncommitted_edits);

        manager.clear_uncommitted_paths("demo");
        let cleared = manager.get_session("demo", "Demo", AppKind::Web, ServeMode::DevServer, vec![], None);
        assert!(!cleared.has_uncommitted_edits);
    }

    #[test]
    fn abort_close_rebuilding_restores_running_or_idle_without_clobbering_other_statuses() {
        let manager = CompanionSessionManager::new();
        {
            let mut sessions = manager.sessions.lock().unwrap();
            let mut active = CompanionSessionEntry::new(
                "active".into(),
                "Active".into(),
                AppKind::Web,
                ServeMode::DevServer,
                false,
                None,
            );
            active.status = CompanionStatus::Rebuilding;
            active.active_turn_id = Some("turn-42".into());
            sessions.insert("active".into(), active);

            let mut idle = CompanionSessionEntry::new(
                "idle".into(),
                "Idle".into(),
                AppKind::Web,
                ServeMode::DevServer,
                false,
                None,
            );
            idle.status = CompanionStatus::Rebuilding;
            sessions.insert("idle".into(), idle);

            let mut errored = CompanionSessionEntry::new(
                "errored".into(),
                "Errored".into(),
                AppKind::Web,
                ServeMode::DevServer,
                false,
                None,
            );
            errored.status = CompanionStatus::Error;
            sessions.insert("errored".into(), errored);
        }

        manager.abort_close_rebuilding("active");
        manager.abort_close_rebuilding("idle");
        manager.abort_close_rebuilding("errored");

        let sessions = manager.sessions.lock().unwrap();
        assert_eq!(sessions["active"].status, CompanionStatus::Running);
        assert_eq!(sessions["idle"].status, CompanionStatus::Idle);
        assert_eq!(sessions["errored"].status, CompanionStatus::Error);
    }

    #[test]
    fn redact_text_with_scrubs_secrets_and_byok_patterns() {
        let redactor = SecretRedactor::new(["my-secret-value-123".to_string()]);
        let out = redact_text_with(&redactor, "k=my-secret-value-123 tok=fictil-tok-abc_123");
        assert!(!out.contains("my-secret-value-123"));
        assert!(!out.contains("fictil-tok-abc_123"));
        assert!(out.contains("[REDACTED_SECRET]"));
    }

    #[test]
    fn has_active_activity_distinguishes_idle_from_active_turns_rebuilds_and_maintenance() {
        let manager = CompanionSessionManager::new();
        assert!(!manager.has_active_activity());

        {
            let mut sessions = manager.sessions.lock().unwrap();
            sessions.insert(
                "demo".into(),
                CompanionSessionEntry::new(
                    "demo".into(),
                    "Demo".into(),
                    AppKind::Web,
                    ServeMode::DevServer,
                    false,
                    None,
                ),
            );
        }
        assert!(
            !manager.has_active_activity(),
            "idle session must not be reported as active activity"
        );

        let guard = manager.begin_maintenance("demo").unwrap();
        assert!(manager.has_active_activity());
        drop(guard);
        assert!(!manager.has_active_activity());

        {
            let mut sessions = manager.sessions.lock().unwrap();
            sessions.get_mut("demo").unwrap().status = CompanionStatus::AwaitingApproval;
        }
        assert!(manager.has_active_activity());

        {
            let mut sessions = manager.sessions.lock().unwrap();
            sessions.get_mut("demo").unwrap().status = CompanionStatus::Rebuilding;
        }
        assert!(manager.has_active_activity());

        {
            let mut sessions = manager.sessions.lock().unwrap();
            let entry = sessions.get_mut("demo").unwrap();
            entry.status = CompanionStatus::Idle;
            entry.active_turn_id = Some("turn-1".into());
        }
        assert!(manager.has_active_activity());
    }
}
