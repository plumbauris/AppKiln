use crate::customizer::MAX_DATA_BACKUP_BYTES;
use crate::error::{redact_error_message, AgentError};
use crate::onboarding::{
    is_safe_manifest_start_command, matches_approved_start, save_approved_start,
};
use crate::policy::{
    is_trust_session_allowed, ApprovalDecision, ApprovalPrompter, ApprovalRequest, PolicyDecision,
    ToolPolicyGate,
};
use crate::provider::{
    ChatMessage, ContentPart, LlmProvider, LlmRequest, LlmStreamEvent, Role, StreamSink,
    ToolCall, ToolDefinition, ToolResult,
};
use crate::tools::{BeforeFirstWriteHook, WorkspaceToolbox};
use async_trait::async_trait;
use fictil_core::{
    is_protected_manifest_env_key, validate_app_id, AppState, FictilManifest, SecretRedactor,
    Settings,
};
use fictil_sandbox::{SandboxContext, SandboxDriver};
use fictil_snapshot::{SnapshotEngine, SnapshotInfo};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const DEFAULT_MAX_AGENT_TURNS: u32 = 20;
const DEFAULT_MAX_HISTORY_MESSAGES: usize = 24;
const DEFAULT_DIAGNOSTICS_LOG_LINES: usize = 80;
const MAX_DIAGNOSTICS_LOG_LINES: usize = 120;
const MAX_TOOL_SUMMARY_CHARS: usize = 240;
const MAX_COMMIT_SUMMARY_CHARS: usize = 80;
const MAX_FOCUSED_DIAGNOSTICS_CHARS: usize = 12_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioImportAppRequest {
    pub source_type: String,
    pub url: Option<String>,
    pub path: Option<String>,
    pub recipe_id: Option<String>,
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioStartedJobRef {
    pub app_id: String,
    pub job_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioAppSnapshotRef {
    pub app_id: String,
    pub snapshot: SnapshotInfo,
}

#[derive(Clone, Debug)]
pub struct StudioAppSandboxTarget {
    pub app_id: String,
    pub app_name: String,
    pub app_state: AppState,
    pub sandbox_dir: PathBuf,
    pub manifest: FictilManifest,
    pub extra_env: HashMap<String, String>,
    pub redactor: SecretRedactor,
}

#[async_trait]
pub trait StudioHostActions: Send + Sync {
    async fn list_apps(&self) -> Result<Value, AgentError>;
    async fn get_app_diagnostics(&self, app_id: &str, log_lines: usize) -> Result<Value, AgentError>;
    async fn get_environment_status(&self) -> Result<Value, AgentError>;
    async fn list_curated_recipes(&self) -> Result<Value, AgentError>;
    async fn import_app(&self, req: StudioImportAppRequest) -> Result<StudioStartedJobRef, AgentError>;
    async fn retry_app_onboarding(&self, app_id: &str) -> Result<StudioStartedJobRef, AgentError>;
    async fn launch_app(&self, app_id: &str) -> Result<Value, AgentError>;
    async fn stop_app(&self, app_id: &str) -> Result<Value, AgentError>;
    async fn rebuild_app(&self, app_id: &str) -> Result<Value, AgentError>;
    async fn install_runtime(&self, kind: &str) -> Result<Value, AgentError>;
    async fn update_network_settings(
        &self,
        mirror_preset: Option<String>,
        inherit_system_proxy: Option<bool>,
    ) -> Result<Value, AgentError>;
    async fn uninstall_app(&self, app_id: &str) -> Result<Value, AgentError>;
    async fn resolve_app_sandbox(
        &self,
        app_id: &str,
        for_write_or_exec: bool,
    ) -> Result<StudioAppSandboxTarget, AgentError>;
}

#[async_trait]
pub trait StudioScopedApprovalPrompter: Send + Sync {
    async fn request_scoped_approval(
        &self,
        scope_key: &str,
        req: ApprovalRequest,
    ) -> Result<ApprovalDecision, AgentError>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioAssistantConfig {
    pub max_agent_turns: u32,
    pub max_history_messages: usize,
    pub max_data_backup_bytes: u64,
}

impl Default for StudioAssistantConfig {
    fn default() -> Self {
        Self {
            max_agent_turns: DEFAULT_MAX_AGENT_TURNS,
            max_history_messages: DEFAULT_MAX_HISTORY_MESSAGES,
            max_data_backup_bytes: MAX_DATA_BACKUP_BYTES,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StudioAssistantTurnRequest {
    pub user_prompt: String,
    pub focused_app_id: Option<String>,
    pub focused_app_diagnostics: Option<Value>,
    pub conversation_history: Vec<ChatMessage>,
    pub ui_language: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioAssistantTurnOutcome {
    pub assistant_text: String,
    pub affected_apps: Vec<String>,
    pub snapshots: Vec<StudioAppSnapshotRef>,
    pub started_jobs: Vec<StudioStartedJobRef>,
    pub mutated_state: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StudioAssistantEvent {
    AiTextDelta {
        delta: String,
    },
    ToolActivity {
        tool_name: String,
        target_app_id: Option<String>,
        summary: String,
        is_error: bool,
    },
    ApprovalRequested {
        scope_key: String,
        request: ApprovalRequest,
    },
    StateMutated,
    StartedJob {
        job: StudioStartedJobRef,
    },
    SnapshotCommitted {
        app_id: String,
        snapshot: SnapshotInfo,
    },
    TurnCompleted {
        outcome: StudioAssistantTurnOutcome,
    },
    TurnFailed {
        message: String,
    },
    TurnCancelled,
}

pub type StudioAssistantEventSink = Arc<dyn Fn(StudioAssistantEvent) + Send + Sync>;

pub struct StudioAssistantDeps {
    pub settings: Settings,
    pub driver: Arc<dyn SandboxDriver>,
    pub git_exe: PathBuf,
    pub provider: Arc<dyn LlmProvider>,
    pub host: Arc<dyn StudioHostActions>,
    pub approval_prompter: Arc<dyn StudioScopedApprovalPrompter>,
    pub redactor: SecretRedactor,
    pub config: StudioAssistantConfig,
    pub event_sink: Option<StudioAssistantEventSink>,
}

pub struct StudioAssistantOrchestrator {
    deps: StudioAssistantDeps,
}

struct TouchedSandboxEntry {
    app_id: String,
    sandbox_dir: PathBuf,
    policy: Arc<ToolPolicyGate>,
    toolbox: WorkspaceToolbox,
    redactor: SecretRedactor,
}

struct TurnState {
    in_turn_trusted: Arc<Mutex<HashSet<String>>>,
    touched_sandboxes: BTreeMap<String, TouchedSandboxEntry>,
    affected_apps: BTreeSet<String>,
    started_jobs: Vec<StudioStartedJobRef>,
    mutated_state: bool,
}

impl TurnState {
    fn new() -> Self {
        Self {
            in_turn_trusted: Arc::new(Mutex::new(HashSet::new())),
            touched_sandboxes: BTreeMap::new(),
            affected_apps: BTreeSet::new(),
            started_jobs: Vec::new(),
            mutated_state: false,
        }
    }
}

struct ToolOutcome {
    content: String,
    target_app_id: Option<String>,
}

struct DenyAllPrompter;

#[async_trait]
impl ApprovalPrompter for DenyAllPrompter {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError> {
        Err(AgentError::PolicyDenied(format!(
            "read-only toolbox must not request approval ({})",
            req.action_kind
        )))
    }
}

struct ScopedExecApprovalAdapter {
    scope_key: String,
    host: Arc<dyn StudioHostActions>,
    app_id: String,
    in_turn_trusted: Arc<Mutex<HashSet<String>>>,
    prompter: Arc<dyn StudioScopedApprovalPrompter>,
    global_redactor: SecretRedactor,
    app_redactor: SecretRedactor,
    event_sink: Option<StudioAssistantEventSink>,
}

#[async_trait]
impl ApprovalPrompter for ScopedExecApprovalAdapter {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError> {
        request_approval_with_scope_impl(
            &self.in_turn_trusted,
            self.prompter.as_ref(),
            &self.global_redactor,
            Some(&self.app_redactor),
            self.event_sink.as_ref(),
            &self.scope_key,
            req,
        )
        .await?;
        // Re-check writability immediately after approval returns to narrow the TOCTOU window.
        self.host.resolve_app_sandbox(&self.app_id, true).await?;
        // Always return AllowOnce so ToolPolicyGate's internal trusted_sessions stays empty
        // and cannot bypass per-scope or allow_trust_session enforcement.
        Ok(ApprovalDecision::AllowOnce)
    }
}

impl StudioAssistantOrchestrator {
    pub fn new(deps: StudioAssistantDeps) -> Self {
        Self { deps }
    }

    pub async fn run_turn(
        &self,
        req: StudioAssistantTurnRequest,
        cancel: CancellationToken,
    ) -> Result<StudioAssistantTurnOutcome, AgentError> {
        if cancel.is_cancelled() {
            self.emit(StudioAssistantEvent::TurnCancelled);
            return Err(AgentError::Cancelled);
        }

        let result = self.execute_turn_inner(req, &cancel).await;
        match result {
            Ok(outcome) => {
                self.emit(StudioAssistantEvent::TurnCompleted {
                    outcome: outcome.clone(),
                });
                Ok(outcome)
            }
            Err(err) => {
                self.emit_error(&err);
                Err(err)
            }
        }
    }

    async fn execute_turn_inner(
        &self,
        req: StudioAssistantTurnRequest,
        cancel: &CancellationToken,
    ) -> Result<StudioAssistantTurnOutcome, AgentError> {
        let mut state = TurnState::new();
        let mut assistant_text = String::new();
        let loop_res = self
            .run_agent_loop(&req, &mut state, &mut assistant_text, cancel)
            .await;
        let commit_summary =
            build_commit_summary(&assistant_text, &req.user_prompt, &self.deps.redactor);

        match loop_res {
            Ok(()) => {
                let snapshots = self
                    .commit_touched_snapshots(&state.touched_sandboxes, &commit_summary)
                    .await?;
                Ok(StudioAssistantTurnOutcome {
                    assistant_text,
                    affected_apps: state.affected_apps.into_iter().collect(),
                    snapshots,
                    started_jobs: state.started_jobs,
                    mutated_state: state.mutated_state,
                })
            }
            Err(err) => {
                if state
                    .touched_sandboxes
                    .values()
                    .any(|entry| entry.toolbox.has_written_files())
                {
                    let _ = self
                        .commit_touched_snapshots(&state.touched_sandboxes, &commit_summary)
                        .await;
                }
                Err(err)
            }
        }
    }

    async fn run_agent_loop(
        &self,
        req: &StudioAssistantTurnRequest,
        state: &mut TurnState,
        assistant_text: &mut String,
        cancel: &CancellationToken,
    ) -> Result<(), AgentError> {
        let redactor = &self.deps.redactor;
        let system_prompt =
            build_studio_system_prompt(req.focused_app_id.as_deref(), &req.ui_language);
        let mut messages = trim_and_redact_history(
            &req.conversation_history,
            self.deps.config.max_history_messages,
            redactor,
        );
        messages.push(build_user_message(req, redactor));

        let tools = studio_tool_definitions();
        let max_turns = self.deps.config.max_agent_turns.max(1);

        for _turn in 0..max_turns {
            ensure_not_cancelled(cancel)?;

            let stream_buf = Arc::new(Mutex::new(String::new()));
            let stream_buf_sink = Arc::clone(&stream_buf);
            let sink_opt = self.deps.event_sink.clone();
            let sink_redactor = redactor.clone();
            let sink: StreamSink = Arc::new(move |ev| {
                let Some(ref out) = sink_opt else {
                    return;
                };
                match ev {
                    LlmStreamEvent::TextDelta(delta) => {
                        let mut buf = stream_buf_sink.lock().unwrap_or_else(|p| p.into_inner());
                        let safe = sink_redactor.redact_stream_chunk(&mut buf, &delta, false);
                        if !safe.is_empty() {
                            out(StudioAssistantEvent::AiTextDelta { delta: safe });
                        }
                    }
                    LlmStreamEvent::Done => {
                        let mut buf = stream_buf_sink.lock().unwrap_or_else(|p| p.into_inner());
                        let tail = sink_redactor.redact_stream_chunk(&mut buf, "", true);
                        if !tail.is_empty() {
                            out(StudioAssistantEvent::AiTextDelta { delta: tail });
                        }
                    }
                    _ => {}
                }
            });

            let llm_req = LlmRequest {
                system_prompt: Some(system_prompt.clone()),
                messages: messages.clone(),
                tools: tools.clone(),
                max_tokens: None,
                temperature: Some(0.0),
            };

            let resp = self
                .deps
                .provider
                .stream_chat(llm_req, sink, cancel.clone())
                .await?;
            ensure_not_cancelled(cancel)?;
            if let Some(ref out) = self.deps.event_sink {
                let mut buf = stream_buf.lock().unwrap_or_else(|p| p.into_inner());
                let tail = redactor.redact_stream_chunk(&mut buf, "", true);
                if !tail.is_empty() {
                    out(StudioAssistantEvent::AiTextDelta { delta: tail });
                }
            }

            let redacted_text = redactor.redact(&resp.text);
            if !redacted_text.is_empty() {
                *assistant_text = redacted_text.clone();
            }

            let assistant_parts = resp.to_assistant_parts(redactor);
            if !assistant_parts.is_empty() {
                messages.push(ChatMessage {
                    role: Role::Assistant,
                    parts: assistant_parts,
                });
            }

            if resp.tool_calls.is_empty() {
                break;
            }

            let mut result_parts = Vec::with_capacity(resp.tool_calls.len());
            for call in resp.tool_calls {
                ensure_not_cancelled(cancel)?;
                let hinted_app_id = call
                    .arguments
                    .get("app_id")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let exec_res = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(AgentError::Cancelled),
                    res = self.execute_tool(&call.name, call.arguments, state) => res,
                };
                let (content, target_app_id, is_error) = match exec_res {
                    Ok(out) => (redactor.redact(&out.content), out.target_app_id, false),
                    Err(AgentError::Cancelled) => return Err(AgentError::Cancelled),
                    Err(err) => (
                        redact_error_message(redactor, &err.to_string()),
                        hinted_app_id,
                        true,
                    ),
                };
                self.emit(StudioAssistantEvent::ToolActivity {
                    tool_name: call.name.clone(),
                    target_app_id,
                    summary: truncate_chars(&content, MAX_TOOL_SUMMARY_CHARS),
                    is_error,
                });
                result_parts.push(ContentPart::ToolResult(ToolResult {
                    call_id: call.id,
                    name: call.name,
                    content,
                    is_error,
                }));
            }
            messages.push(ChatMessage {
                role: Role::Tool,
                parts: result_parts,
            });
        }

        ensure_not_cancelled(cancel)?;
        Ok(())
    }

    async fn execute_tool(
        &self,
        name: &str,
        args: Value,
        state: &mut TurnState,
    ) -> Result<ToolOutcome, AgentError> {
        match name {
            // Layer 1 — Global Read-Only Tools
            "list_apps" => {
                let value = self.deps.host.list_apps().await?;
                Ok(ToolOutcome {
                    content: self.encode_redacted_json(&value, None)?,
                    target_app_id: None,
                })
            }
            "get_app_diagnostics" => {
                let app_id = required_valid_app_id(&args, "app_id")?;
                let log_lines = optional_usize(&args, "log_lines")
                    .unwrap_or(DEFAULT_DIAGNOSTICS_LOG_LINES)
                    .clamp(1, MAX_DIAGNOSTICS_LOG_LINES);
                let value = self
                    .deps
                    .host
                    .get_app_diagnostics(&app_id, log_lines)
                    .await?;
                Ok(ToolOutcome {
                    content: self.encode_redacted_json(&value, None)?,
                    target_app_id: Some(app_id),
                })
            }
            "get_environment_status" => {
                let value = self.deps.host.get_environment_status().await?;
                Ok(ToolOutcome {
                    content: self.encode_redacted_json(&value, None)?,
                    target_app_id: None,
                })
            }
            "list_curated_recipes" => {
                let value = self.deps.host.list_curated_recipes().await?;
                Ok(ToolOutcome {
                    content: self.encode_redacted_json(&value, None)?,
                    target_app_id: None,
                })
            }

            // Layer 1 — Global Host Action Tools
            "import_app" => self.tool_import_app(&args, state).await,
            "retry_app_onboarding" => self.tool_retry_app_onboarding(&args, state).await,
            "launch_app" => {
                self.tool_lifecycle_action(
                    &args,
                    state,
                    "host_launch_app",
                    "需要确认启动应用",
                    "Confirm launching app",
                    "launch",
                )
                .await
            }
            "stop_app" => {
                self.tool_lifecycle_action(
                    &args,
                    state,
                    "host_stop_app",
                    "需要确认停止应用",
                    "Confirm stopping app",
                    "stop",
                )
                .await
            }
            "rebuild_app" => {
                self.tool_lifecycle_action(
                    &args,
                    state,
                    "host_rebuild_app",
                    "需要确认重新构建应用",
                    "Confirm rebuilding app",
                    "rebuild",
                )
                .await
            }
            "install_runtime" => self.tool_install_runtime(&args, state).await,
            "update_network_settings" => self.tool_update_network_settings(&args, state).await,
            "uninstall_app" => self.tool_uninstall_app(&args, state).await,

            // Layer 2 — Per-App Sandbox Tools (Read-Only)
            "app_list_files" => self.tool_app_read(&args, "list_files", |a| {
                let mut obj = serde_json::Map::new();
                copy_optional_field(a, &mut obj, "path");
                copy_optional_field(a, &mut obj, "max_depth");
                copy_optional_field(a, &mut obj, "max_entries");
                Ok(Value::Object(obj))
            })
            .await,
            "app_read_file" => self.tool_app_read(&args, "read_file", |a| {
                let mut obj = serde_json::Map::new();
                let path = required_str(a, "path")?;
                obj.insert("path".into(), Value::String(path.to_string()));
                copy_optional_field(a, &mut obj, "start_line");
                copy_optional_field(a, &mut obj, "end_line");
                Ok(Value::Object(obj))
            })
            .await,
            "app_search_files" => self.tool_app_read(&args, "search_text", |a| {
                let mut obj = serde_json::Map::new();
                let query = required_str(a, "query")?;
                obj.insert("query".into(), Value::String(query.to_string()));
                copy_optional_field(a, &mut obj, "path");
                copy_optional_field(a, &mut obj, "case_sensitive");
                copy_optional_field(a, &mut obj, "max_results");
                Ok(Value::Object(obj))
            })
            .await,

            // Layer 2 — Per-App Sandbox Tools (Write / Manifest / Exec)
            "app_write_file" => self.tool_app_write_file(&args, state).await,
            "app_patch_file" => self.tool_app_patch_file(&args, state).await,
            "app_write_manifest" => self.tool_app_write_manifest(&args, state).await,
            "app_run_command" => self.tool_app_run_command(&args, state).await,

            other => Err(AgentError::ToolExecution(format!("unknown tool: {other}"))),
        }
    }

    async fn tool_import_app(
        &self,
        args: &Value,
        state: &mut TurnState,
    ) -> Result<ToolOutcome, AgentError> {
        let source_type = required_str(args, "source_type")?.trim().to_ascii_lowercase();
        let url = optional_non_empty_str(args, "url");
        let path = optional_non_empty_str(args, "path");
        let recipe_id = optional_non_empty_str(args, "recipe_id");
        let name = optional_non_empty_str(args, "name");

        let source_summary = match source_type.as_str() {
            "git" => {
                let u = url.as_deref().ok_or_else(|| {
                    AgentError::ToolExecution("source_type='git' requires non-empty 'url'".into())
                })?;
                format!("git:{u}")
            }
            "local_dir" => {
                let p = path.as_deref().ok_or_else(|| {
                    AgentError::ToolExecution(
                        "source_type='local_dir' requires non-empty 'path'".into(),
                    )
                })?;
                format!("local_dir:{p}")
            }
            "recipe" => {
                let r = recipe_id.as_deref().ok_or_else(|| {
                    AgentError::ToolExecution(
                        "source_type='recipe' requires non-empty 'recipe_id'".into(),
                    )
                })?;
                format!("recipe:{r}")
            }
            other => {
                return Err(AgentError::ToolExecution(format!(
                    "invalid source_type '{other}'; expected 'git', 'local_dir', or 'recipe'"
                )));
            }
        };

        let import_req = StudioImportAppRequest {
            source_type,
            url,
            path,
            recipe_id,
            name,
        };
        let approval = build_approval_request(
            "studio",
            "host_import",
            "需要确认导入新应用",
            "Confirm importing a new app",
            format!("主页助手希望导入应用：{source_summary}"),
            format!("The Studio assistant wants to import an app from: {source_summary}"),
            "将创建新的沙盒并启动导入与安装任务。",
            "This will create a new app sandbox and start an onboarding job.",
            format!("import_app {source_summary}"),
        );
        self.request_approval_with_scope(&state.in_turn_trusted, "host:import", None, approval)
            .await?;

        let job = self.deps.host.import_app(import_req).await?;
        state.mutated_state = true;
        state.affected_apps.insert(job.app_id.clone());
        state.started_jobs.push(job.clone());
        self.emit(StudioAssistantEvent::StateMutated);
        self.emit(StudioAssistantEvent::StartedJob { job: job.clone() });

        let payload = json!({
            "app_id": job.app_id,
            "job_id": job.job_id,
            "status": "started",
        });
        Ok(ToolOutcome {
            content: self.encode_redacted_json(&payload, None)?,
            target_app_id: Some(job.app_id),
        })
    }

    async fn tool_retry_app_onboarding(
        &self,
        args: &Value,
        state: &mut TurnState,
    ) -> Result<ToolOutcome, AgentError> {
        let app_id = required_valid_app_id(args, "app_id")?;
        let approval = build_approval_request(
            &app_id,
            "host_retry_onboarding",
            "需要确认重试应用部署",
            "Confirm retrying app onboarding",
            format!("主页助手希望重新运行应用 {app_id} 的导入/部署任务。"),
            format!("The Studio assistant wants to retry onboarding for app '{app_id}'."),
            "将启动后台部署流程并可能重新安装依赖或启动应用。",
            "This will start an onboarding job that may install dependencies or launch the app.",
            format!("retry_app_onboarding {app_id}"),
        );
        self.request_approval_with_scope(&state.in_turn_trusted, "host:onboarding", None, approval)
            .await?;

        let job = self.deps.host.retry_app_onboarding(&app_id).await?;
        state.mutated_state = true;
        state.affected_apps.insert(job.app_id.clone());
        state.started_jobs.push(job.clone());
        self.emit(StudioAssistantEvent::StateMutated);
        self.emit(StudioAssistantEvent::StartedJob { job: job.clone() });

        let payload = json!({
            "app_id": job.app_id,
            "job_id": job.job_id,
            "status": "started",
        });
        Ok(ToolOutcome {
            content: self.encode_redacted_json(&payload, None)?,
            target_app_id: Some(job.app_id),
        })
    }

    async fn tool_lifecycle_action(
        &self,
        args: &Value,
        state: &mut TurnState,
        action_kind: &str,
        title_zh: &str,
        title_en: &str,
        verb: &str,
    ) -> Result<ToolOutcome, AgentError> {
        let app_id = required_valid_app_id(args, "app_id")?;
        let approval = build_approval_request(
            &app_id,
            action_kind,
            title_zh,
            title_en,
            format!("主页助手希望执行 {verb}：{app_id}"),
            format!("The Studio assistant wants to {verb} app '{app_id}'."),
            "该操作会改变应用的运行或构建状态。",
            "This action will change the app's running or build state.",
            format!("{verb}_app {app_id}"),
        );
        self.request_approval_with_scope(&state.in_turn_trusted, "host:lifecycle", None, approval)
            .await?;

        let value = match verb {
            "launch" => self.deps.host.launch_app(&app_id).await?,
            "stop" => self.deps.host.stop_app(&app_id).await?,
            "rebuild" => self.deps.host.rebuild_app(&app_id).await?,
            _ => unreachable!("unsupported lifecycle verb"),
        };
        state.mutated_state = true;
        state.affected_apps.insert(app_id.clone());
        self.emit(StudioAssistantEvent::StateMutated);

        Ok(ToolOutcome {
            content: self.encode_redacted_json(&value, None)?,
            target_app_id: Some(app_id),
        })
    }

    async fn tool_install_runtime(
        &self,
        args: &Value,
        state: &mut TurnState,
    ) -> Result<ToolOutcome, AgentError> {
        let kind = required_str(args, "kind")?.trim().to_ascii_lowercase();
        if !matches!(kind.as_str(), "uv" | "node" | "pnpm" | "min_git") {
            return Err(AgentError::ToolExecution(format!(
                "invalid runtime kind '{kind}'; expected 'uv', 'node', 'pnpm', or 'min_git'"
            )));
        }
        let approval = build_approval_request(
            "studio",
            "host_install_runtime",
            "需要确认安装托管运行时",
            "Confirm installing managed runtime",
            format!("主页助手希望安装运行时：{kind}"),
            format!("The Studio assistant wants to install managed runtime: {kind}."),
            "将从配置的镜像下载并安装到 Fictil 托管目录。",
            "This will download and install the runtime into Fictil's managed directory.",
            format!("install_runtime {kind}"),
        );
        self.request_approval_with_scope(&state.in_turn_trusted, "host:runtime", None, approval)
            .await?;

        let value = self.deps.host.install_runtime(&kind).await?;
        state.mutated_state = true;
        self.emit(StudioAssistantEvent::StateMutated);

        Ok(ToolOutcome {
            content: self.encode_redacted_json(&value, None)?,
            target_app_id: None,
        })
    }

    async fn tool_update_network_settings(
        &self,
        args: &Value,
        state: &mut TurnState,
    ) -> Result<ToolOutcome, AgentError> {
        let mirror_preset = match args.get("mirror_preset") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let s = v.as_str().ok_or_else(|| {
                    AgentError::ToolExecution("'mirror_preset' must be a string".into())
                })?;
                let normalized = s.trim().to_ascii_lowercase();
                if !matches!(normalized.as_str(), "global" | "china") {
                    return Err(AgentError::ToolExecution(format!(
                        "invalid mirror_preset '{normalized}'; expected 'global' or 'china'"
                    )));
                }
                Some(normalized)
            }
        };
        let inherit_system_proxy = match args.get("inherit_system_proxy") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_bool().ok_or_else(|| {
                AgentError::ToolExecution("'inherit_system_proxy' must be a boolean".into())
            })?),
        };
        if mirror_preset.is_none() && inherit_system_proxy.is_none() {
            return Err(AgentError::ToolExecution(
                "provide at least one of 'mirror_preset' or 'inherit_system_proxy'".into(),
            ));
        }

        let summary = format!(
            "mirror_preset={}, inherit_system_proxy={}",
            mirror_preset.as_deref().unwrap_or("<unchanged>"),
            inherit_system_proxy
                .map(|b| b.to_string())
                .unwrap_or_else(|| "<unchanged>".into())
        );
        let approval = build_approval_request(
            "studio",
            "host_update_settings",
            "需要确认修改网络设置",
            "Confirm updating network settings",
            format!("主页助手希望更新网络设置：{summary}"),
            format!("The Studio assistant wants to update network settings: {summary}"),
            "仅影响镜像源与系统代理继承，不会修改密钥或 FictilRoot。",
            "Only changes download mirror preset and system proxy inheritance; keys and FictilRoot are untouched.",
            format!("update_network_settings {summary}"),
        );
        self.request_approval_with_scope(&state.in_turn_trusted, "host:settings", None, approval)
            .await?;

        let value = self
            .deps
            .host
            .update_network_settings(mirror_preset, inherit_system_proxy)
            .await?;
        state.mutated_state = true;
        self.emit(StudioAssistantEvent::StateMutated);

        Ok(ToolOutcome {
            content: self.encode_redacted_json(&value, None)?,
            target_app_id: None,
        })
    }

    async fn tool_uninstall_app(
        &self,
        args: &Value,
        state: &mut TurnState,
    ) -> Result<ToolOutcome, AgentError> {
        let app_id = required_valid_app_id(args, "app_id")?;
        let approval = build_approval_request(
            &app_id,
            "uninstall_app",
            "高风险操作：确认卸载应用",
            "High-risk action: confirm uninstalling app",
            format!("主页助手请求卸载应用：{app_id}"),
            format!("The Studio assistant wants to uninstall app '{app_id}'."),
            "卸载会移除应用沙盒与快捷方式，此操作不支持会话信任，每次均需手动确认。",
            "Uninstalling removes the app sandbox and shortcuts. Session trust is disabled for this action.",
            format!("uninstall_app {app_id}"),
        );
        debug_assert!(!approval.allow_trust_session);
        self.request_approval_with_scope(&state.in_turn_trusted, "host:uninstall", None, approval)
            .await?;

        let value = self.deps.host.uninstall_app(&app_id).await?;
        state.touched_sandboxes.remove(&app_id.to_ascii_lowercase());
        state.mutated_state = true;
        state.affected_apps.insert(app_id.clone());
        self.emit(StudioAssistantEvent::StateMutated);

        Ok(ToolOutcome {
            content: self.encode_redacted_json(&value, None)?,
            target_app_id: Some(app_id),
        })
    }

    async fn tool_app_read<F>(
        &self,
        args: &Value,
        toolbox_method: &str,
        build_args: F,
    ) -> Result<ToolOutcome, AgentError>
    where
        F: FnOnce(&Value) -> Result<Value, AgentError>,
    {
        let app_id = required_valid_app_id(args, "app_id")?;
        let forward_args = build_args(args)?;
        let target = self.deps.host.resolve_app_sandbox(&app_id, false).await?;
        validate_app_id(&target.app_id)
            .map_err(|e| AgentError::ToolExecution(format!("invalid resolved app_id: {e}")))?;

        let policy = Arc::new(ToolPolicyGate::new(
            target.sandbox_dir.clone(),
            target.app_id.clone(),
            Arc::new(DenyAllPrompter),
        ));
        let sandbox_ctx = SandboxContext {
            app_id: target.app_id.clone(),
            sandbox_dir: target.sandbox_dir.clone(),
            manifest: target.manifest.clone(),
            settings: self.deps.settings.clone(),
            extra_env: target.extra_env.clone(),
        };
        let toolbox = WorkspaceToolbox::new(
            policy,
            Arc::clone(&self.deps.driver),
            sandbox_ctx,
            target.redactor.clone(),
        );
        let out = toolbox.execute(toolbox_method, forward_args).await?;
        Ok(ToolOutcome {
            content: redact_with_optional(&self.deps.redactor, Some(&target.redactor), &out),
            target_app_id: Some(target.app_id),
        })
    }

    async fn ensure_writable_sandbox(
        &self,
        app_id: &str,
        state: &mut TurnState,
    ) -> Result<(String, AppState), AgentError> {
        let target = self.deps.host.resolve_app_sandbox(app_id, true).await?;
        validate_app_id(&target.app_id)
            .map_err(|e| AgentError::ToolExecution(format!("invalid resolved app_id: {e}")))?;
        let scope_id = target.app_id.to_ascii_lowercase();
        let app_state = target.app_state;

        if !state.touched_sandboxes.contains_key(&scope_id) {
            let exec_scope = format!("sandbox:{scope_id}:exec");
            let adapter = Arc::new(ScopedExecApprovalAdapter {
                scope_key: exec_scope,
                host: Arc::clone(&self.deps.host),
                app_id: target.app_id.clone(),
                in_turn_trusted: Arc::clone(&state.in_turn_trusted),
                prompter: Arc::clone(&self.deps.approval_prompter),
                global_redactor: self.deps.redactor.clone(),
                app_redactor: target.redactor.clone(),
                event_sink: self.deps.event_sink.clone(),
            });
            let policy = Arc::new(ToolPolicyGate::new(
                target.sandbox_dir.clone(),
                target.app_id.clone(),
                adapter,
            ));
            let sandbox_ctx = SandboxContext {
                app_id: target.app_id.clone(),
                sandbox_dir: target.sandbox_dir.clone(),
                manifest: target.manifest.clone(),
                settings: self.deps.settings.clone(),
                extra_env: target.extra_env.clone(),
            };
            let hook = self.build_pre_write_hook(&target);
            let toolbox = WorkspaceToolbox::new(
                Arc::clone(&policy),
                Arc::clone(&self.deps.driver),
                sandbox_ctx,
                target.redactor.clone(),
            )
            .with_before_first_write(hook);
            state.touched_sandboxes.insert(
                scope_id.clone(),
                TouchedSandboxEntry {
                    app_id: target.app_id,
                    sandbox_dir: target.sandbox_dir,
                    policy,
                    toolbox,
                    redactor: target.redactor,
                },
            );
        }

        Ok((scope_id, app_state))
    }

    async fn tool_app_write_file(
        &self,
        args: &Value,
        state: &mut TurnState,
    ) -> Result<ToolOutcome, AgentError> {
        let app_id = required_valid_app_id(args, "app_id")?;
        let path = required_str(args, "path")?.to_string();
        let content = args
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| AgentError::ToolExecution("missing string field 'content'".into()))?
            .to_string();

        let (scope_id, _app_state) = self.ensure_writable_sandbox(&app_id, state).await?;
        let (canonical_app_id, app_redactor) = {
            let entry = &state.touched_sandboxes[&scope_id];
            entry.policy.check_write_path(&path)?;
            (entry.app_id.clone(), entry.redactor.clone())
        };

        let approval = build_approval_request(
            &canonical_app_id,
            "sandbox_write_file",
            "需要确认写入应用文件",
            "Confirm writing app file",
            format!("主页助手希望写入 {canonical_app_id} 的文件：{path}"),
            format!("The Studio assistant wants to write '{path}' in app '{canonical_app_id}'."),
            "将在修改前自动备份运行时数据，并在本轮结束后生成 Git 快照。",
            "Runtime data will be backed up before the first edit and committed as a Git snapshot.",
            format!("write_file {canonical_app_id}:{path}"),
        );
        let scope_key = format!("sandbox:{scope_id}:write");
        self.request_approval_with_scope(
            &state.in_turn_trusted,
            &scope_key,
            Some(&app_redactor),
            approval,
        )
        .await?;

        // Re-check writability immediately after approval returns to narrow the TOCTOU window.
        let refreshed = self
            .deps
            .host
            .resolve_app_sandbox(&canonical_app_id, true)
            .await?;

        let entry = &state.touched_sandboxes[&scope_id];
        let mut out = entry
            .toolbox
            .execute("write_file", json!({ "path": path, "content": content }))
            .await?;
        if refreshed.app_state == AppState::Installed
            && entry.toolbox.current_manifest().build.is_some()
        {
            out.push_str(
                "\nNote: This installed app defines manifest.build; call rebuild_app before launch_app so the running build reflects your edits.",
            );
        }
        state.mutated_state = true;
        state.affected_apps.insert(canonical_app_id.clone());
        self.emit(StudioAssistantEvent::StateMutated);

        Ok(ToolOutcome {
            content: redact_with_optional(&self.deps.redactor, Some(&app_redactor), &out),
            target_app_id: Some(canonical_app_id),
        })
    }

    async fn tool_app_patch_file(
        &self,
        args: &Value,
        state: &mut TurnState,
    ) -> Result<ToolOutcome, AgentError> {
        let app_id = required_valid_app_id(args, "app_id")?;
        let path = required_str(args, "path")?.to_string();
        let old_text = required_str(args, "old_text")?.to_string();
        if old_text.is_empty() {
            return Err(AgentError::ToolExecution(
                "old_text must not be empty".into(),
            ));
        }
        let new_text = args
            .get("new_text")
            .and_then(Value::as_str)
            .ok_or_else(|| AgentError::ToolExecution("missing string field 'new_text'".into()))?
            .to_string();
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let (scope_id, _app_state) = self.ensure_writable_sandbox(&app_id, state).await?;
        let (canonical_app_id, app_redactor) = {
            let entry = &state.touched_sandboxes[&scope_id];
            entry.policy.check_read_path(&path)?;
            entry.policy.check_write_path(&path)?;
            (entry.app_id.clone(), entry.redactor.clone())
        };

        let approval = build_approval_request(
            &canonical_app_id,
            "sandbox_patch_file",
            "需要确认修改应用文件",
            "Confirm patching app file",
            format!("主页助手希望局部修改 {canonical_app_id} 的文件：{path}"),
            format!("The Studio assistant wants to patch '{path}' in app '{canonical_app_id}'."),
            "将在修改前自动备份运行时数据，并在本轮结束后生成 Git 快照。",
            "Runtime data will be backed up before the first edit and committed as a Git snapshot.",
            format!("patch_file {canonical_app_id}:{path}"),
        );
        let scope_key = format!("sandbox:{scope_id}:write");
        self.request_approval_with_scope(
            &state.in_turn_trusted,
            &scope_key,
            Some(&app_redactor),
            approval,
        )
        .await?;

        // Re-check writability immediately after approval returns to narrow the TOCTOU window.
        let refreshed = self
            .deps
            .host
            .resolve_app_sandbox(&canonical_app_id, true)
            .await?;

        let entry = &state.touched_sandboxes[&scope_id];
        let mut out = entry
            .toolbox
            .execute(
                "patch_file",
                json!({
                    "path": path,
                    "find": old_text,
                    "replace": new_text,
                    "replace_all": replace_all,
                }),
            )
            .await?;
        if refreshed.app_state == AppState::Installed
            && entry.toolbox.current_manifest().build.is_some()
        {
            out.push_str(
                "\nNote: This installed app defines manifest.build; call rebuild_app before launch_app so the running build reflects your edits.",
            );
        }
        state.mutated_state = true;
        state.affected_apps.insert(canonical_app_id.clone());
        self.emit(StudioAssistantEvent::StateMutated);

        Ok(ToolOutcome {
            content: redact_with_optional(&self.deps.redactor, Some(&app_redactor), &out),
            target_app_id: Some(canonical_app_id),
        })
    }

    async fn tool_app_write_manifest(
        &self,
        args: &Value,
        state: &mut TurnState,
    ) -> Result<ToolOutcome, AgentError> {
        let app_id = required_valid_app_id(args, "app_id")?;
        let manifest_val = args
            .get("manifest")
            .cloned()
            .ok_or_else(|| AgentError::ToolExecution("missing object field 'manifest'".into()))?;
        let manifest: FictilManifest = serde_json::from_value(manifest_val.clone())
            .map_err(|e| AgentError::ToolExecution(format!("invalid FictilManifest JSON: {e}")))?;

        let (scope_id, _app_state) = self.ensure_writable_sandbox(&app_id, state).await?;
        let (canonical_app_id, sandbox_dir, app_redactor, needs_start_approval) = {
            let entry = &state.touched_sandboxes[&scope_id];
            if manifest.id != entry.app_id {
                return Err(AgentError::PolicyDenied(format!(
                    "manifest id {:?} does not match sandbox app_id {:?}",
                    manifest.id, entry.app_id
                )));
            }
            manifest
                .validate()
                .map_err(|e| AgentError::ToolExecution(format!("manifest validation failed: {e}")))?;
            validate_manifest_before_prompt(&entry.policy, &entry.toolbox.current_manifest(), &manifest)?;

            let start_decision = entry
                .policy
                .classify_command(&manifest.start.cmd, &manifest.start.args);
            let needs_start = match start_decision {
                PolicyDecision::Deny { reason } => {
                    return Err(AgentError::PolicyDenied(format!(
                        "manifest start command denied by policy: {reason}"
                    )));
                }
                PolicyDecision::Allow => false,
                PolicyDecision::RequireApproval(ref req) => {
                    let exempt = req.action_kind == "command_exec"
                        && bare_command_stem(&manifest.start.cmd).is_some_and(|stem| {
                            is_safe_manifest_start_command(
                                &entry.policy,
                                &stem,
                                manifest.start.cwd.as_deref().unwrap_or("."),
                                &manifest.start.args,
                            )
                        });
                    !exempt && !matches_approved_start(&entry.sandbox_dir, &manifest)
                }
            };
            (
                entry.app_id.clone(),
                entry.sandbox_dir.clone(),
                entry.redactor.clone(),
                needs_start,
            )
        };

        let (scope_key, approval) = if needs_start_approval {
            let display_start = format_display_command(
                &manifest.start.cmd,
                &manifest.start.args,
                manifest.start.cwd.as_deref(),
            );
            let req = build_approval_request(
                &canonical_app_id,
                "manifest_start_change",
                "高风险操作：确认修改应用启动命令",
                "High-risk action: confirm changing app start command",
                format!(
                    "主页助手希望将 {canonical_app_id} 的启动命令修改为：{display_start}"
                ),
                format!(
                    "The Studio assistant wants to change '{canonical_app_id}' start command to: {display_start}"
                ),
                "每次启动该应用都会运行此命令。此操作不支持会话信任，批准后将同步更新 .fictil/approved_start.json。",
                "This command runs every time the app launches. Session trust is disabled; approval updates .fictil/approved_start.json.",
                display_start,
            );
            debug_assert!(!req.allow_trust_session);
            (format!("sandbox:{scope_id}:manifest_start"), req)
        } else {
            let req = build_approval_request(
                &canonical_app_id,
                "sandbox_write_manifest",
                "需要确认更新应用清单",
                "Confirm updating app manifest",
                format!("主页助手希望更新 {canonical_app_id} 的 fictil.manifest.json。"),
                format!("The Studio assistant wants to update fictil.manifest.json for '{canonical_app_id}'."),
                "不会修改未获批的新启动命令，并会在修改前自动备份运行时数据。",
                "Runtime data will be backed up before the first edit and committed as a Git snapshot.",
                format!("write_manifest {canonical_app_id}"),
            );
            (format!("sandbox:{scope_id}:write"), req)
        };

        self.request_approval_with_scope(
            &state.in_turn_trusted,
            &scope_key,
            Some(&app_redactor),
            approval,
        )
        .await?;

        // Re-check writability immediately after approval returns to narrow the TOCTOU window.
        self.deps
            .host
            .resolve_app_sandbox(&canonical_app_id, true)
            .await?;

        let entry = &state.touched_sandboxes[&scope_id];
        let mut out = entry
            .toolbox
            .execute("write_manifest", json!({ "manifest": manifest_val }))
            .await?;
        // Record mutation immediately once fictil.manifest.json is written, even if saving
        // .fictil/approved_start.json fails afterwards.
        state.mutated_state = true;
        state.affected_apps.insert(canonical_app_id.clone());
        self.emit(StudioAssistantEvent::StateMutated);
        if needs_start_approval {
            save_approved_start(&sandbox_dir, &manifest)?;
            out.push_str(" (updated .fictil/approved_start.json)");
        }

        Ok(ToolOutcome {
            content: redact_with_optional(&self.deps.redactor, Some(&app_redactor), &out),
            target_app_id: Some(canonical_app_id),
        })
    }

    async fn tool_app_run_command(
        &self,
        args: &Value,
        state: &mut TurnState,
    ) -> Result<ToolOutcome, AgentError> {
        let app_id = required_valid_app_id(args, "app_id")?;
        let cmd = required_str(args, "cmd")?.to_string();
        let mut forward = serde_json::Map::new();
        forward.insert("cmd".into(), Value::String(cmd));
        copy_optional_field(args, &mut forward, "args");
        copy_optional_field(args, &mut forward, "cwd");
        copy_optional_field(args, &mut forward, "timeout_sec");

        let (scope_id, _app_state) = self.ensure_writable_sandbox(&app_id, state).await?;
        let entry = &state.touched_sandboxes[&scope_id];
        let out = entry
            .toolbox
            .execute("run_command", Value::Object(forward))
            .await?;
        state.mutated_state = true;
        state.affected_apps.insert(entry.app_id.clone());
        self.emit(StudioAssistantEvent::StateMutated);

        Ok(ToolOutcome {
            content: redact_with_optional(&self.deps.redactor, Some(&entry.redactor), &out),
            target_app_id: Some(entry.app_id.clone()),
        })
    }

    fn build_pre_write_hook(&self, target: &StudioAppSandboxTarget) -> BeforeFirstWriteHook {
        let sandbox_dir = target.sandbox_dir.clone();
        let git_exe = self.deps.git_exe.clone();
        let manifest = target.manifest.clone();
        let max_bytes = self.deps.config.max_data_backup_bytes;
        let global_redactor = self.deps.redactor.clone();
        let app_redactor = target.redactor.clone();

        Arc::new(move || {
            let engine = SnapshotEngine::new(sandbox_dir.clone(), git_exe.clone());
            engine.init_or_sync(&manifest).map_err(|e| {
                AgentError::ToolExecution(format!(
                    "pre-write snapshot sync failed: {}",
                    redact_with_optional(&global_redactor, Some(&app_redactor), &e.to_string())
                ))
            })?;
            engine
                .backup_runtime_data("HEAD", &manifest, max_bytes)
                .map_err(|e| {
                    AgentError::ToolExecution(format!(
                        "pre-write data backup failed: {}",
                        redact_with_optional(&global_redactor, Some(&app_redactor), &e.to_string())
                    ))
                })?;
            Ok(())
        })
    }

    async fn commit_touched_snapshots(
        &self,
        touched: &BTreeMap<String, TouchedSandboxEntry>,
        commit_summary: &str,
    ) -> Result<Vec<StudioAppSnapshotRef>, AgentError> {
        let mut committed = Vec::new();
        for entry in touched.values() {
            if !entry.toolbox.has_written_files() || !entry.sandbox_dir.is_dir() {
                continue;
            }
            let app_id = entry.app_id.clone();
            let sandbox_dir = entry.sandbox_dir.clone();
            let git_exe = self.deps.git_exe.clone();
            let latest_manifest = entry.toolbox.current_manifest();
            let summary = redact_with_optional(
                &self.deps.redactor,
                Some(&entry.redactor),
                commit_summary,
            );
            let global_redactor = self.deps.redactor.clone();
            let app_redactor = entry.redactor.clone();

            let snapshot = tokio::task::spawn_blocking(move || {
                let engine = SnapshotEngine::new(sandbox_dir, git_exe);
                engine.init_or_sync(&latest_manifest)?;
                engine.commit_snapshot(&summary)
            })
            .await
            .map_err(|e| {
                AgentError::ToolExecution(format!("snapshot commit task failed for {app_id}: {e}"))
            })?
            .map_err(|e| {
                AgentError::ToolExecution(format!(
                    "snapshot commit failed for {app_id}: {}",
                    redact_with_optional(&global_redactor, Some(&app_redactor), &e.to_string())
                ))
            })?;

            self.emit(StudioAssistantEvent::SnapshotCommitted {
                app_id: app_id.clone(),
                snapshot: snapshot.clone(),
            });
            committed.push(StudioAppSnapshotRef { app_id, snapshot });
        }
        Ok(committed)
    }

    async fn request_approval_with_scope(
        &self,
        in_turn_trusted: &Arc<Mutex<HashSet<String>>>,
        scope_key: &str,
        extra_redactor: Option<&SecretRedactor>,
        req: ApprovalRequest,
    ) -> Result<(), AgentError> {
        request_approval_with_scope_impl(
            in_turn_trusted,
            self.deps.approval_prompter.as_ref(),
            &self.deps.redactor,
            extra_redactor,
            self.deps.event_sink.as_ref(),
            scope_key,
            req,
        )
        .await
    }

    fn encode_redacted_json(
        &self,
        value: &Value,
        extra_redactor: Option<&SecretRedactor>,
    ) -> Result<String, AgentError> {
        let raw = serde_json::to_string_pretty(value)
            .map_err(|e| AgentError::ToolExecution(format!("json encode failed: {e}")))?;
        Ok(redact_with_optional(&self.deps.redactor, extra_redactor, &raw))
    }

    fn emit(&self, event: StudioAssistantEvent) {
        if let Some(ref sink) = self.deps.event_sink {
            sink(event);
        }
    }

    fn emit_error(&self, err: &AgentError) {
        match err {
            AgentError::Cancelled => self.emit(StudioAssistantEvent::TurnCancelled),
            other => self.emit(StudioAssistantEvent::TurnFailed {
                message: redact_error_message(&self.deps.redactor, &other.to_string()),
            }),
        }
    }
}

async fn request_approval_with_scope_impl(
    in_turn_trusted: &Arc<Mutex<HashSet<String>>>,
    prompter: &dyn StudioScopedApprovalPrompter,
    global_redactor: &SecretRedactor,
    extra_redactor: Option<&SecretRedactor>,
    event_sink: Option<&StudioAssistantEventSink>,
    scope_key: &str,
    req: ApprovalRequest,
) -> Result<(), AgentError> {
    let redacted = redact_approval_request(req, global_redactor, extra_redactor);
    if redacted.allow_trust_session {
        let trusted = in_turn_trusted
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(scope_key);
        if trusted {
            return Ok(());
        }
    }
    if let Some(sink) = event_sink {
        sink(StudioAssistantEvent::ApprovalRequested {
            scope_key: scope_key.to_string(),
            request: redacted.clone(),
        });
    }
    match prompter
        .request_scoped_approval(scope_key, redacted.clone())
        .await?
    {
        ApprovalDecision::AllowOnce | ApprovalDecision::UpgradeToTrusted => Ok(()),
        ApprovalDecision::TrustSession => {
            if redacted.allow_trust_session {
                in_turn_trusted
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(scope_key.to_string());
            }
            Ok(())
        }
        ApprovalDecision::Deny => Err(AgentError::ApprovalDenied(format!(
            "{} ({})",
            redacted.summary_en, redacted.raw_command
        ))),
    }
}

fn redact_approval_request(
    req: ApprovalRequest,
    global_redactor: &SecretRedactor,
    extra_redactor: Option<&SecretRedactor>,
) -> ApprovalRequest {
    ApprovalRequest {
        id: req.id,
        app_id: req.app_id,
        action_kind: req.action_kind,
        title_zh: redact_with_optional(global_redactor, extra_redactor, &req.title_zh),
        title_en: redact_with_optional(global_redactor, extra_redactor, &req.title_en),
        summary_zh: redact_with_optional(global_redactor, extra_redactor, &req.summary_zh),
        summary_en: redact_with_optional(global_redactor, extra_redactor, &req.summary_en),
        impact_zh: redact_with_optional(global_redactor, extra_redactor, &req.impact_zh),
        impact_en: redact_with_optional(global_redactor, extra_redactor, &req.impact_en),
        raw_command: redact_with_optional(global_redactor, extra_redactor, &req.raw_command),
        allow_trust_session: req.allow_trust_session,
    }
}

fn redact_with_optional(
    global_redactor: &SecretRedactor,
    extra_redactor: Option<&SecretRedactor>,
    input: &str,
) -> String {
    match extra_redactor {
        Some(extra) => global_redactor.redact(&extra.redact(input)),
        None => global_redactor.redact(input),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_approval_request(
    app_id: &str,
    action_kind: &str,
    title_zh: impl Into<String>,
    title_en: impl Into<String>,
    summary_zh: impl Into<String>,
    summary_en: impl Into<String>,
    impact_zh: impl Into<String>,
    impact_en: impl Into<String>,
    raw_command: impl Into<String>,
) -> ApprovalRequest {
    ApprovalRequest {
        id: Uuid::new_v4().to_string(),
        app_id: app_id.to_string(),
        action_kind: action_kind.to_string(),
        title_zh: title_zh.into(),
        title_en: title_en.into(),
        summary_zh: summary_zh.into(),
        summary_en: summary_en.into(),
        impact_zh: impact_zh.into(),
        impact_en: impact_en.into(),
        raw_command: raw_command.into(),
        allow_trust_session: is_trust_session_allowed(action_kind),
    }
}

fn validate_manifest_before_prompt(
    policy: &ToolPolicyGate,
    existing_manifest: &FictilManifest,
    manifest: &FictilManifest,
) -> Result<(), AgentError> {
    for (idx, step) in manifest.setup.iter().enumerate() {
        for key in step.env.keys() {
            if is_protected_manifest_env_key(key) {
                return Err(AgentError::PolicyDenied(format!(
                    "manifest setup[{idx}].env must not set protected environment variable {key:?}"
                )));
            }
        }
        if let Some(cwd) = &step.cwd {
            policy.check_read_path(cwd)?;
        }
        if let PolicyDecision::Deny { reason } = policy.classify_command(&step.cmd, &step.args) {
            return Err(AgentError::PolicyDenied(format!(
                "manifest setup[{idx}] command denied by policy: {reason}"
            )));
        }
    }
    for key in manifest.start.env.keys() {
        if is_protected_manifest_env_key(key) {
            return Err(AgentError::PolicyDenied(format!(
                "manifest start.env must not set protected environment variable {key:?}"
            )));
        }
    }
    if let Some(cwd) = &manifest.start.cwd {
        policy.check_read_path(cwd)?;
    }
    if let Some(build) = &manifest.build {
        if let Some(static_dist) = build.static_dist_trimmed() {
            let (_, rel) = policy
                .check_read_path(static_dist)
                .and_then(|_| policy.check_write_path_with_rel(static_dist))?;
            if rel.as_os_str().is_empty() {
                return Err(AgentError::PolicyDenied(
                    "build.staticDist must not point to workspace root".into(),
                ));
            }
        }
        if let Some(output_binary) = build.output_binary_trimmed() {
            let (_, rel) = policy
                .check_read_path(output_binary)
                .and_then(|_| policy.check_write_path_with_rel(output_binary))?;
            if rel.as_os_str().is_empty() {
                return Err(AgentError::PolicyDenied(
                    "build.outputBinary must not point to workspace root".into(),
                ));
            }
        }
        if let PolicyDecision::Deny { reason } = policy.classify_command(&build.cmd, &build.args) {
            return Err(AgentError::PolicyDenied(format!(
                "manifest build command denied by policy: {reason}"
            )));
        }
    }

    let new_userdata: BTreeSet<String> = manifest
        .userdata_paths
        .iter()
        .map(|p| normalize_userdata_entry(p))
        .filter(|p| !p.is_empty())
        .collect();
    for protected in &existing_manifest.userdata_paths {
        let norm = normalize_userdata_entry(protected);
        if !norm.is_empty() && !new_userdata.contains(&norm) {
            return Err(AgentError::PolicyDenied(format!(
                "manifest update must not remove existing userdataPaths entry: {protected:?}"
            )));
        }
    }
    Ok(())
}

fn normalize_userdata_entry(raw: &str) -> String {
    let unified = raw.trim().replace('\\', "/");
    let trimmed = unified.trim_start_matches("./").trim_end_matches('/');
    trimmed
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches(|c: char| c == ' ' || c == '.').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

fn bare_command_stem(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('\\') {
        return None;
    }
    let lower = trimmed
        .trim_end_matches(|c: char| c == ' ' || c == '.')
        .to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".com"))
        .unwrap_or(&lower);
    Some(stem.to_string())
}

fn format_display_command(cmd: &str, args: &[String], cwd: Option<&str>) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    for token in std::iter::once(cmd).chain(args.iter().map(String::as_str)) {
        if token.is_empty() || token.chars().any(char::is_whitespace) {
            parts.push(format!("\"{}\"", token.replace('"', "\\\"")));
        } else {
            parts.push(token.to_string());
        }
    }
    let cmd_str = parts.join(" ");
    match cwd.map(str::trim).filter(|s| !s.is_empty() && *s != ".") {
        Some(dir) => format!("{cmd_str} (cwd: {dir})"),
        None => cmd_str,
    }
}

fn required_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, AgentError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| AgentError::ToolExecution(format!("missing string field '{key}'")))
}

fn required_valid_app_id(args: &Value, key: &str) -> Result<String, AgentError> {
    let raw = required_str(args, key)?.trim();
    validate_app_id(raw).map_err(|e| AgentError::ToolExecution(format!("invalid app_id: {e}")))?;
    Ok(raw.to_string())
}

fn optional_non_empty_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn optional_usize(args: &Value, key: &str) -> Option<usize> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
}

fn copy_optional_field(src: &Value, dst: &mut serde_json::Map<String, Value>, key: &str) {
    if let Some(val) = src.get(key) {
        if !val.is_null() {
            dst.insert(key.to_string(), val.clone());
        }
    }
}

fn trim_and_redact_history(
    history: &[ChatMessage],
    max_messages: usize,
    redactor: &SecretRedactor,
) -> Vec<ChatMessage> {
    if max_messages == 0 || history.is_empty() {
        return Vec::new();
    }
    let filtered: Vec<&ChatMessage> = history.iter().filter(|m| m.role != Role::System).collect();
    let mut start = filtered.len().saturating_sub(max_messages);
    while start < filtered.len() && filtered[start].role == Role::Tool {
        start += 1;
    }
    filtered[start..]
        .iter()
        .map(|msg| ChatMessage {
            role: msg.role,
            parts: msg
                .parts
                .iter()
                .map(|part| match part {
                    ContentPart::Text(t) => ContentPart::Text(redactor.redact(t)),
                    ContentPart::OpenAiReasoningContent(r) => {
                        ContentPart::OpenAiReasoningContent(redactor.redact(r))
                    }
                    ContentPart::GeminiSignedText {
                        text,
                        thought_signature,
                    } => ContentPart::GeminiSignedText {
                        text: redactor.redact(text),
                        thought_signature: thought_signature.clone(),
                    },
                    ContentPart::ToolCall(call) => ContentPart::ToolCall(ToolCall {
                        id: redactor.redact(&call.id),
                        name: redactor.redact(&call.name),
                        arguments: redact_json_value(&call.arguments, redactor),
                    }),
                    ContentPart::GeminiSignedToolCall {
                        call,
                        thought_signature,
                    } => ContentPart::GeminiSignedToolCall {
                        call: ToolCall {
                            id: redactor.redact(&call.id),
                            name: redactor.redact(&call.name),
                            arguments: redact_json_value(&call.arguments, redactor),
                        },
                        thought_signature: thought_signature.clone(),
                    },
                    ContentPart::ToolResult(r) => ContentPart::ToolResult(ToolResult {
                        call_id: redactor.redact(&r.call_id),
                        name: redactor.redact(&r.name),
                        content: redactor.redact(&r.content),
                        is_error: r.is_error,
                    }),
                    other => other.clone(),
                })
                .collect(),
        })
        .collect()
}

fn redact_json_value(value: &Value, redactor: &SecretRedactor) -> Value {
    match value {
        Value::String(s) => Value::String(redactor.redact(s)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| redact_json_value(v, redactor)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (redactor.redact(k), redact_json_value(v, redactor)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn build_user_message(req: &StudioAssistantTurnRequest, redactor: &SecretRedactor) -> ChatMessage {
    let mut sections = Vec::new();
    sections.push(redactor.redact(&req.user_prompt));

    if let Some(ref focused_id) = req.focused_app_id {
        let trimmed = focused_id.trim();
        if !trimmed.is_empty() {
            sections.push(format!("Focused app_id: {}", redactor.redact(trimmed)));
        }
    }
    if let Some(ref diag) = req.focused_app_diagnostics {
        let encoded = serde_json::to_string_pretty(diag).unwrap_or_default();
        let redacted = redactor.redact(&encoded);
        sections.push(format!(
            "Focused app diagnostics (redacted):\n```json\n{}\n```",
            truncate_chars(&redacted, MAX_FOCUSED_DIAGNOSTICS_CHARS)
        ));
    }

    ChatMessage {
        role: Role::User,
        parts: vec![ContentPart::Text(sections.join("\n\n"))],
    }
}

fn build_studio_system_prompt(focused_app_id: Option<&str>, ui_language: &str) -> String {
    let lang_instruction = if ui_language.to_ascii_lowercase().starts_with("zh") {
        "Respond clearly and concisely in Simplified Chinese (zh-CN)."
    } else if ui_language.trim().is_empty() {
        "Respond clearly and concisely in the user's language."
    } else {
        "Respond clearly and concisely in the user's UI language (English if en)."
    };
    let focus_note = focused_app_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|id| format!("- The user currently focused app \"{id}\"; use it when they refer to \"this app\" or \"当前应用\".\n"))
        .unwrap_or_default();

    format!(
        "You are Fictil Studio's home AI assistant.\n\
         You can inspect apps/diagnostics/environments/recipes (read-only), perform host actions (with user approval), and inspect or repair individual app sandboxes on demand.\n\
         Rules:\n\
         - {lang_instruction}\n\
         {focus_note}\
         - Diagnose genuinely incompatible stacks (such as Rust/C++/Docker-only projects without a supported Windows web/GUI runtime path) honestly instead of fabricating fictil.manifest.json files.\n\
         - After editing source files on an Installed web app that defines manifest.build, call rebuild_app before launch_app.\n\
         - If a write or command fails because an app is running, Uninstalling, onboarding, or in a Companion turn, explain clearly or offer to call stop_app first.\n\
         - Never ask for, read, write, or echo .env* files, API keys, or DPAPI secret values.\n\
         - Never attempt to modify AI provider keys, FictilRoot, or autostartEnabled.\n\
         - Prefer minimal, surgical edits via app_patch_file or app_write_file."
    )
}

fn build_commit_summary(
    assistant_text: &str,
    user_prompt: &str,
    redactor: &SecretRedactor,
) -> String {
    let redacted_assistant = redactor.redact(assistant_text);
    let redacted_prompt = redactor.redact(user_prompt);
    let candidate = redacted_assistant
        .lines()
        .chain(redacted_prompt.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Studio assistant edits");
    truncate_chars(candidate, MAX_COMMIT_SUMMARY_CHARS)
}

fn ensure_not_cancelled(cancel: &CancellationToken) -> Result<(), AgentError> {
    if cancel.is_cancelled() {
        Err(AgentError::Cancelled)
    } else {
        Ok(())
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let prefix: String = s.chars().take(max_chars).collect();
    format!("{prefix}...")
}

fn studio_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        // Layer 1 — Global Read-Only
        ToolDefinition {
            name: "list_apps".into(),
            description: "List all registered Fictil apps with state, kind, and summary metadata.".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "get_app_diagnostics".into(),
            description: "Read redacted diagnostics, status, and recent logs for a specific app.".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "app_id": { "type": "string" },
                    "log_lines": { "type": "integer", "minimum": 1, "maximum": 120 }
                },
                "required": ["app_id"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "get_environment_status".into(),
            description: "Inspect managed runtime availability (uv, node, pnpm, min_git) and network settings.".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "list_curated_recipes".into(),
            description: "List Fictil curated recipes available for one-click import.".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        // Layer 1 — Global Host Actions
        ToolDefinition {
            name: "import_app".into(),
            description: "Start importing a new app from git, local_dir, or a curated recipe (requires approval).".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "source_type": { "type": "string", "enum": ["git", "local_dir", "recipe"] },
                    "url": { "type": "string" },
                    "path": { "type": "string" },
                    "recipe_id": { "type": "string" },
                    "name": { "type": "string" }
                },
                "required": ["source_type"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "retry_app_onboarding".into(),
            description: "Retry onboarding for a failed or draft app (requires approval).".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "app_id": { "type": "string" }
                },
                "required": ["app_id"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "launch_app".into(),
            description: "Launch an installed or draft app (requires approval).".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "app_id": { "type": "string" }
                },
                "required": ["app_id"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "stop_app".into(),
            description: "Stop a running app so its files can be safely repaired (requires approval).".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "app_id": { "type": "string" }
                },
                "required": ["app_id"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "rebuild_app".into(),
            description: "Rebuild an app's staticDist bundle via manifest.build (requires approval).".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "app_id": { "type": "string" }
                },
                "required": ["app_id"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "install_runtime".into(),
            description: "Install a managed runtime (uv, node, pnpm, or min_git) (requires approval).".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["uv", "node", "pnpm", "min_git"] }
                },
                "required": ["kind"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "update_network_settings".into(),
            description: "Update mirror_preset (global/china) and/or inherit_system_proxy (requires approval).".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "mirror_preset": { "type": "string", "enum": ["global", "china"] },
                    "inherit_system_proxy": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "uninstall_app".into(),
            description: "Permanently uninstall an app (high-risk; always requires explicit single-use confirmation).".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "app_id": { "type": "string" }
                },
                "required": ["app_id"],
                "additionalProperties": false
            }),
        },
        // Layer 2 — Per-App Sandbox Tools
        ToolDefinition {
            name: "app_list_files".into(),
            description: "List files inside a specific app's sandbox workspace (read-only).".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "app_id": { "type": "string" },
                    "path": { "type": "string" },
                    "max_depth": { "type": "integer", "minimum": 1, "maximum": 10 },
                    "max_entries": { "type": "integer", "minimum": 1, "maximum": 2000 }
                },
                "required": ["app_id"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "app_read_file".into(),
            description: "Read a UTF-8 file inside a specific app's sandbox workspace (read-only; secrets blocked).".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "app_id": { "type": "string" },
                    "path": { "type": "string" },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 }
                },
                "required": ["app_id", "path"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "app_search_files".into(),
            description: "Search literal text inside a specific app's sandbox workspace (read-only).".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "app_id": { "type": "string" },
                    "query": { "type": "string", "minLength": 1 },
                    "path": { "type": "string" },
                    "case_sensitive": { "type": "boolean" },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 500 }
                },
                "required": ["app_id", "query"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "app_write_file".into(),
            description: "Create or overwrite a file in an app's sandbox workspace (requires scoped write approval).".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "app_id": { "type": "string" },
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["app_id", "path", "content"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "app_patch_file".into(),
            description: "Apply an exact find/replace patch in an app's sandbox workspace (requires scoped write approval).".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "app_id": { "type": "string" },
                    "path": { "type": "string" },
                    "old_text": { "type": "string", "minLength": 1 },
                    "new_text": { "type": "string" },
                    "replace_all": { "type": "boolean" }
                },
                "required": ["app_id", "path", "old_text", "new_text"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "app_write_manifest".into(),
            description: "Validate and save fictil.manifest.json for an app. Non-exempt Yellow start changes require explicit non-trustable approval and update .fictil/approved_start.json.".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "app_id": { "type": "string" },
                    "manifest": { "type": "object" }
                },
                "required": ["app_id", "manifest"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "app_run_command".into(),
            description: "Run a command inside an app's isolated sandbox, gated by ToolPolicyGate under the app's exec scope.".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "app_id": { "type": "string" },
                    "cmd": { "type": "string" },
                    "args": { "type": "array", "items": { "type": "string" } },
                    "cwd": { "type": "string" },
                    "timeout_sec": { "type": "integer", "minimum": 1, "maximum": 600 }
                },
                "required": ["app_id", "cmd"],
                "additionalProperties": false
            }),
        },
    ]
}
