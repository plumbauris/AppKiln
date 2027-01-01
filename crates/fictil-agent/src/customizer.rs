use crate::error::{redact_error_message, AgentError};
use crate::policy::{ApprovalDecision, ApprovalPrompter, ApprovalRequest, ToolPolicyGate};
use crate::provider::{
    ChatMessage, ContentPart, LlmProvider, LlmRequest, LlmStreamEvent, Role, StreamSink,
    ToolCall, ToolResult,
};
use crate::tools::{BeforeFirstWriteHook, WorkspaceToolbox};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use fictil_core::{FictilManifest, SecretRedactor, Settings};
use fictil_sandbox::{SandboxContext, SandboxDriver};
use fictil_snapshot::{DataBackupResult, SnapshotEngine, SnapshotInfo};
use fictil_window::{BrowserErrorEntry, PickedElementInfo};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

pub const MAX_DATA_BACKUP_BYTES: u64 = 50 * 1024 * 1024;
pub const MAX_SCREENSHOT_PNG_BYTES: usize = 8 * 1024 * 1024;
pub const DEPENDENCY_MANIFEST_FILES: &[&str] = &[
    "package.json",
    "pnpm-lock.yaml",
    "package-lock.json",
    "yarn.lock",
    "pyproject.toml",
    "requirements.txt",
    "uv.lock",
];

const DEFAULT_MAX_AGENT_TURNS: u32 = 16;
const DEFAULT_MAX_HISTORY_MESSAGES: usize = 20;
const MAX_BACKEND_LOG_LINES: usize = 80;
const MAX_BROWSER_ERROR_ENTRIES: usize = 40;
const MAX_TOOL_SUMMARY_CHARS: usize = 240;
const MAX_COMMIT_SUMMARY_CHARS: usize = 80;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

pub fn touches_dependency_manifest(paths: &[String]) -> bool {
    paths.iter().any(|raw| {
        let basename = raw.rsplit(['/', '\\']).next().unwrap_or(raw.as_str());
        DEPENDENCY_MANIFEST_FILES
            .iter()
            .any(|manifest| basename.eq_ignore_ascii_case(manifest))
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomizerConfig {
    pub max_agent_turns: u32,
    pub max_history_messages: usize,
    pub max_data_backup_bytes: u64,
}

impl Default for CustomizerConfig {
    fn default() -> Self {
        Self {
            max_agent_turns: DEFAULT_MAX_AGENT_TURNS,
            max_history_messages: DEFAULT_MAX_HISTORY_MESSAGES,
            max_data_backup_bytes: MAX_DATA_BACKUP_BYTES,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CustomizationTurnRequest {
    pub user_prompt: String,
    pub screenshot_png_base64: Option<String>,
    pub picked_element: Option<PickedElementInfo>,
    pub recent_backend_logs: Vec<String>,
    pub recent_browser_errors: Vec<BrowserErrorEntry>,
    pub conversation_history: Vec<ChatMessage>,
    pub ui_language: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomizationTurnOutcome {
    pub assistant_text: String,
    pub modified_paths: Vec<PathBuf>,
    pub created_paths: Vec<PathBuf>,
    pub snapshot: Option<SnapshotInfo>,
    pub data_backup: Option<DataBackupResult>,
    pub deps_changed: bool,
    pub manifest_changed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CustomizerEvent {
    AiTextDelta {
        delta: String,
    },
    ToolActivity {
        tool_name: String,
        summary: String,
        is_error: bool,
    },
    ApprovalRequested {
        request: ApprovalRequest,
    },
    PreWriteBackup {
        result: DataBackupResult,
    },
    SnapshotCommitted {
        snapshot: SnapshotInfo,
    },
    TurnCompleted {
        outcome: CustomizationTurnOutcome,
    },
    TurnFailed {
        message: String,
    },
    TurnCancelled,
}

pub type CustomizerEventSink = Arc<dyn Fn(CustomizerEvent) + Send + Sync>;

#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct CustomizerTurnError {
    #[source]
    pub error: AgentError,
    pub created_paths: Vec<PathBuf>,
    pub has_written_files: bool,
}

pub struct CustomizerDeps {
    pub app_id: String,
    pub sandbox_dir: PathBuf,
    pub manifest: FictilManifest,
    pub settings: Settings,
    pub extra_env: HashMap<String, String>,
    pub driver: Arc<dyn SandboxDriver>,
    pub git_exe: PathBuf,
    pub provider: Arc<dyn LlmProvider>,
    pub approval_prompter: Arc<dyn ApprovalPrompter>,
    pub redactor: SecretRedactor,
    pub config: CustomizerConfig,
    pub event_sink: Option<CustomizerEventSink>,
}

pub struct CustomizerOrchestrator {
    deps: CustomizerDeps,
}

impl CustomizerOrchestrator {
    pub fn new(deps: CustomizerDeps) -> Self {
        Self { deps }
    }

    pub async fn run_turn(
        &self,
        req: CustomizationTurnRequest,
        cancel: CancellationToken,
    ) -> Result<CustomizationTurnOutcome, CustomizerTurnError> {
        let redactor = &self.deps.redactor;

        if cancel.is_cancelled() {
            self.emit(CustomizerEvent::TurnCancelled);
            return Err(CustomizerTurnError {
                error: AgentError::Cancelled,
                created_paths: Vec::new(),
                has_written_files: false,
            });
        }

        if req
            .screenshot_png_base64
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            && !self.deps.settings.ai.resolve_active().inputs.image
        {
            let err = AgentError::InvalidConfig(
                "Active AI model does not accept image inputs; remove the screenshot or enable image input for this model in Settings."
                    .into(),
            );
            self.emit_error(redactor, &err);
            return Err(CustomizerTurnError {
                error: err,
                created_paths: Vec::new(),
                has_written_files: false,
            });
        }

        let validated_png = match req.screenshot_png_base64.as_deref() {
            Some(raw) => match validate_screenshot_png_base64(raw) {
                Ok(b64) => Some(b64),
                Err(err) => {
                    self.emit_error(redactor, &err);
                    return Err(CustomizerTurnError {
                        error: err,
                        created_paths: Vec::new(),
                        has_written_files: false,
                    });
                }
            },
            None => None,
        };

        let forwarding_prompter = Arc::new(CustomizerApprovalPrompter {
            inner: Arc::clone(&self.deps.approval_prompter),
            redactor: redactor.clone(),
            event_sink: self.deps.event_sink.clone(),
        });
        let policy = Arc::new(ToolPolicyGate::new(
            self.deps.sandbox_dir.clone(),
            self.deps.app_id.clone(),
            forwarding_prompter,
        ));
        let sandbox_ctx = SandboxContext {
            app_id: self.deps.app_id.clone(),
            sandbox_dir: self.deps.sandbox_dir.clone(),
            manifest: self.deps.manifest.clone(),
            settings: self.deps.settings.clone(),
            extra_env: self.deps.extra_env.clone(),
        };

        let backup_slot: Arc<Mutex<Option<DataBackupResult>>> = Arc::new(Mutex::new(None));
        let hook = self.build_pre_write_hook(Arc::clone(&backup_slot));
        let toolbox = WorkspaceToolbox::new(
            policy,
            Arc::clone(&self.deps.driver),
            sandbox_ctx,
            redactor.clone(),
        )
        .with_before_first_write(hook);

        let result = self
            .execute_turn_inner(&toolbox, &backup_slot, req, validated_png, &cancel)
            .await;

        match result {
            Ok(outcome) => {
                self.emit(CustomizerEvent::TurnCompleted {
                    outcome: outcome.clone(),
                });
                Ok(outcome)
            }
            Err(error) => {
                self.emit_error(redactor, &error);
                Err(CustomizerTurnError {
                    error,
                    created_paths: toolbox.created_paths(),
                    has_written_files: toolbox.has_written_files(),
                })
            }
        }
    }

    fn build_pre_write_hook(
        &self,
        backup_slot: Arc<Mutex<Option<DataBackupResult>>>,
    ) -> BeforeFirstWriteHook {
        let sandbox_dir = self.deps.sandbox_dir.clone();
        let git_exe = self.deps.git_exe.clone();
        let manifest = self.deps.manifest.clone();
        let max_bytes = self.deps.config.max_data_backup_bytes;
        let redactor = self.deps.redactor.clone();
        let event_sink = self.deps.event_sink.clone();

        Arc::new(move || {
            let engine = SnapshotEngine::new(sandbox_dir.clone(), git_exe.clone());
            engine.init_or_sync(&manifest).map_err(|e| {
                AgentError::ToolExecution(format!(
                    "pre-write snapshot sync failed: {}",
                    redactor.redact(&e.to_string())
                ))
            })?;
            let result = engine
                .backup_runtime_data("HEAD", &manifest, max_bytes)
                .map_err(|e| {
                    AgentError::ToolExecution(format!(
                        "pre-write data backup failed: {}",
                        redactor.redact(&e.to_string())
                    ))
                })?;
            *backup_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(result.clone());
            if let Some(ref sink) = event_sink {
                sink(CustomizerEvent::PreWriteBackup { result });
            }
            Ok(())
        })
    }

    async fn execute_turn_inner(
        &self,
        toolbox: &WorkspaceToolbox,
        backup_slot: &Arc<Mutex<Option<DataBackupResult>>>,
        req: CustomizationTurnRequest,
        validated_png: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<CustomizationTurnOutcome, AgentError> {
        let redactor = &self.deps.redactor;
        let system_prompt = build_customizer_system_prompt(&self.deps.app_id, &req.ui_language);
        let mut messages =
            trim_and_redact_history(&req.conversation_history, self.deps.config.max_history_messages, redactor);
        let user_message = build_user_message(&req, validated_png, redactor);
        messages.push(user_message);

        let pre_turn_rev = {
            let engine = SnapshotEngine::new(self.deps.sandbox_dir.clone(), self.deps.git_exe.clone());
            tokio::task::spawn_blocking(move || engine.list_snapshots())
                .await
                .map_err(|e| AgentError::ToolExecution(format!("snapshot query task failed: {e}")))?
                .ok()
                .and_then(|snaps| snaps.into_iter().next().map(|s| s.rev))
        };

        let tools = toolbox.tool_definitions();
        let max_turns = self.deps.config.max_agent_turns.max(1);
        let mut assistant_text = String::new();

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
                            out(CustomizerEvent::AiTextDelta { delta: safe });
                        }
                    }
                    LlmStreamEvent::Done => {
                        let mut buf = stream_buf_sink.lock().unwrap_or_else(|p| p.into_inner());
                        let tail = sink_redactor.redact_stream_chunk(&mut buf, "", true);
                        if !tail.is_empty() {
                            out(CustomizerEvent::AiTextDelta { delta: tail });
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
                    out(CustomizerEvent::AiTextDelta { delta: tail });
                }
            }

            let redacted_text = redactor.redact(&resp.text);
            if !redacted_text.is_empty() {
                assistant_text = redacted_text.clone();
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
                let exec_res = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(AgentError::Cancelled),
                    res = toolbox.execute(&call.name, call.arguments) => res,
                };
                let (content, is_error) = match exec_res {
                    Ok(out) => (redactor.redact(&out), false),
                    Err(AgentError::Cancelled) => return Err(AgentError::Cancelled),
                    Err(err) => (redact_error_message(redactor, &err.to_string()), true),
                };
                self.emit(CustomizerEvent::ToolActivity {
                    tool_name: call.name.clone(),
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

        let has_written = toolbox.has_written_files();
        let modified_paths = toolbox.modified_paths();
        let created_paths = toolbox.created_paths();
        let manifest_changed = toolbox.manifest_changed();

        if !has_written {
            return Ok(CustomizationTurnOutcome {
                assistant_text,
                modified_paths,
                created_paths,
                snapshot: None,
                data_backup: None,
                deps_changed: false,
                manifest_changed: false,
            });
        }

        let data_backup = backup_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let commit_summary = build_commit_summary(&assistant_text, &req.user_prompt, redactor);
        let latest_manifest = if manifest_changed {
            toolbox.current_manifest()
        } else {
            self.deps.manifest.clone()
        };
        let engine = SnapshotEngine::new(self.deps.sandbox_dir.clone(), self.deps.git_exe.clone());
        let mod_strs: Vec<String> = modified_paths
            .iter()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect();

        let (snapshot, committed_changed) = tokio::task::spawn_blocking(move || {
            engine.init_or_sync(&latest_manifest)?;
            let snap = engine.commit_snapshot(&commit_summary)?;
            let diff_paths = match pre_turn_rev {
                Some(ref prev) => engine.changed_files_between(prev, &snap.rev)?,
                None => Vec::new(),
            };
            Ok::<_, fictil_snapshot::SnapshotError>((snap, diff_paths))
        })
        .await
        .map_err(|e| AgentError::ToolExecution(format!("snapshot commit task failed: {e}")))?
        .map_err(|e| {
            AgentError::ToolExecution(format!(
                "snapshot commit failed: {}",
                redactor.redact(&e.to_string())
            ))
        })?;

        let deps_changed =
            touches_dependency_manifest(&mod_strs) || touches_dependency_manifest(&committed_changed);

        self.emit(CustomizerEvent::SnapshotCommitted {
            snapshot: snapshot.clone(),
        });

        Ok(CustomizationTurnOutcome {
            assistant_text,
            modified_paths,
            created_paths,
            snapshot: Some(snapshot),
            data_backup,
            deps_changed,
            manifest_changed,
        })
    }

    fn emit(&self, event: CustomizerEvent) {
        if let Some(ref sink) = self.deps.event_sink {
            sink(event);
        }
    }

    fn emit_error(&self, redactor: &SecretRedactor, err: &AgentError) {
        match err {
            AgentError::Cancelled => self.emit(CustomizerEvent::TurnCancelled),
            other => self.emit(CustomizerEvent::TurnFailed {
                message: redact_error_message(redactor, &other.to_string()),
            }),
        }
    }
}

struct CustomizerApprovalPrompter {
    inner: Arc<dyn ApprovalPrompter>,
    redactor: SecretRedactor,
    event_sink: Option<CustomizerEventSink>,
}

#[async_trait]
impl ApprovalPrompter for CustomizerApprovalPrompter {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError> {
        let redacted = ApprovalRequest {
            id: req.id,
            app_id: req.app_id,
            action_kind: req.action_kind,
            title_zh: self.redactor.redact(&req.title_zh),
            title_en: self.redactor.redact(&req.title_en),
            summary_zh: self.redactor.redact(&req.summary_zh),
            summary_en: self.redactor.redact(&req.summary_en),
            impact_zh: self.redactor.redact(&req.impact_zh),
            impact_en: self.redactor.redact(&req.impact_en),
            raw_command: self.redactor.redact(&req.raw_command),
            allow_trust_session: req.allow_trust_session,
        };
        if let Some(ref sink) = self.event_sink {
            sink(CustomizerEvent::ApprovalRequested {
                request: redacted.clone(),
            });
        }
        self.inner.request_approval(redacted).await
    }
}

fn validate_screenshot_png_base64(raw_b64: &str) -> Result<String, AgentError> {
    let trimmed = raw_b64.trim();
    if trimmed.is_empty() {
        return Err(AgentError::InvalidConfig(
            "screenshot_png_base64 must not be empty".into(),
        ));
    }
    let max_encoded_len = MAX_SCREENSHOT_PNG_BYTES.div_ceil(3) * 4 + 4;
    if trimmed.len() > max_encoded_len {
        return Err(AgentError::InvalidConfig(format!(
            "screenshot_png_base64 exceeds maximum allowed PNG size ({MAX_SCREENSHOT_PNG_BYTES} bytes)"
        )));
    }
    let decoded = BASE64_STANDARD
        .decode(trimmed)
        .map_err(|e| AgentError::InvalidConfig(format!("invalid screenshot Base64: {e}")))?;
    if decoded.len() > MAX_SCREENSHOT_PNG_BYTES {
        return Err(AgentError::InvalidConfig(format!(
            "decoded screenshot PNG size {} exceeds limit {MAX_SCREENSHOT_PNG_BYTES}",
            decoded.len()
        )));
    }
    if decoded.len() < PNG_SIGNATURE.len() || &decoded[..PNG_SIGNATURE.len()] != PNG_SIGNATURE {
        return Err(AgentError::InvalidConfig(
            "screenshot payload does not start with valid PNG signature".into(),
        ));
    }
    Ok(trimmed.to_string())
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

fn redact_json_value(value: &serde_json::Value, redactor: &SecretRedactor) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => serde_json::Value::String(redactor.redact(s)),
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(|v| redact_json_value(v, redactor)).collect())
        }
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(k, v)| (redactor.redact(k), redact_json_value(v, redactor)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn build_user_message(
    req: &CustomizationTurnRequest,
    validated_png: Option<String>,
    redactor: &SecretRedactor,
) -> ChatMessage {
    let mut parts = Vec::new();
    if let Some(data) = validated_png {
        parts.push(ContentPart::ImagePngBase64 { data });
    }

    let mut sections = Vec::new();
    sections.push(redactor.redact(&req.user_prompt));

    if let Some(ref picked) = req.picked_element {
        let picked_json = serde_json::to_string_pretty(picked).unwrap_or_default();
        sections.push(format!(
            "Picked UI element:\n```json\n{}\n```",
            redactor.redact(&picked_json)
        ));
    }

    if !req.recent_backend_logs.is_empty() {
        let start = req
            .recent_backend_logs
            .len()
            .saturating_sub(MAX_BACKEND_LOG_LINES);
        let redacted_lines: Vec<String> = req.recent_backend_logs[start..]
            .iter()
            .map(|line| redactor.redact(line))
            .collect();
        sections.push(format!(
            "Recent backend logs (redacted):\n{}",
            redacted_lines.join("\n")
        ));
    }

    if !req.recent_browser_errors.is_empty() {
        let start = req
            .recent_browser_errors
            .len()
            .saturating_sub(MAX_BROWSER_ERROR_ENTRIES);
        let lines: Vec<String> = req.recent_browser_errors[start..]
            .iter()
            .map(|err| {
                let source = err.source.as_deref().unwrap_or("-");
                let status = err
                    .status
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "-".into());
                let raw = format!(
                    "[{:?}] status={} source={} {}",
                    err.kind, status, source, err.message
                );
                redactor.redact(&raw)
            })
            .collect();
        sections.push(format!(
            "Recent browser errors (redacted):\n{}",
            lines.join("\n")
        ));
    }

    parts.push(ContentPart::Text(sections.join("\n\n")));
    ChatMessage {
        role: Role::User,
        parts,
    }
}

fn build_customizer_system_prompt(app_id: &str, ui_language: &str) -> String {
    let lang_instruction = if ui_language.to_ascii_lowercase().starts_with("zh") {
        "Respond clearly and concisely in Simplified Chinese (zh-CN)."
    } else if ui_language.trim().is_empty() {
        "Respond clearly and concisely in the user's language."
    } else {
        "Respond clearly and concisely in the user's UI language (English if en)."
    };
    format!(
        "You are Fictil's live customization assistant for sandboxed app \"{app_id}\".\n\
         Rules:\n\
         - {lang_instruction}\n\
         - Answer questions directly without modifying files when no code change is requested.\n\
         - When modifying the app, prefer minimal, surgical edits via patch_file/write_file.\n\
         - Never read, write, or leak .env* files or secrets.\n\
         - Do not touch unrelated user data files or start long-running background servers.\n\
         - If you change fictil.manifest.json, call write_manifest with id \"{app_id}\" and preserve all existing userdataPaths."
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
        .unwrap_or("AI customization");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_commit_summary_redacts_multiline_secrets_before_splitting_lines() {
        let secret = "first-line-secret\nsecond-line-secret";
        let redactor = SecretRedactor::new([secret.to_string()]);
        let summary = build_commit_summary("", secret, &redactor);
        assert!(!summary.contains("first-line-secret"));
        assert!(!summary.contains("second-line-secret"));
        assert_eq!(summary, "[REDACTED_SECRET]");
    }

    struct UnusedDriver;

    #[async_trait]
    impl SandboxDriver for UnusedDriver {
        fn id(&self) -> &'static str {
            "unused"
        }
        fn capabilities(&self) -> fictil_sandbox::SandboxCapabilities {
            fictil_sandbox::SandboxCapabilities {
                supports_hardlinks: false,
                supports_job_objects: false,
                supports_loopback_isolation: false,
                supports_gui_windows: false,
            }
        }
        async fn ensure_runtimes(
            &self,
            _spec: &fictil_core::RuntimeSpec,
            _progress: Option<fictil_sandbox::ProgressSink>,
        ) -> Result<(), fictil_sandbox::SandboxError> {
            Ok(())
        }
        async fn exec_command(
            &self,
            _ctx: &SandboxContext,
            _cmd: fictil_sandbox::CommandSpec,
        ) -> Result<fictil_sandbox::CommandOutput, fictil_sandbox::SandboxError> {
            panic!("should not execute command")
        }
        async fn launch_app(
            &self,
            _ctx: &SandboxContext,
            _launch_spec: &fictil_sandbox::LaunchSpec,
        ) -> Result<fictil_sandbox::RunningSandboxHandle, fictil_sandbox::SandboxError> {
            panic!("should not launch app")
        }
        async fn list_pids(
            &self,
            _handle_id: &fictil_sandbox::SandboxHandleId,
        ) -> Result<Vec<u32>, fictil_sandbox::SandboxError> {
            Ok(Vec::new())
        }
        async fn terminate_tree(
            &self,
            _handle_id: &fictil_sandbox::SandboxHandleId,
        ) -> Result<(), fictil_sandbox::SandboxError> {
            Ok(())
        }
    }

    #[derive(Debug)]
    struct FailIfCalledProvider;

    #[async_trait]
    impl LlmProvider for FailIfCalledProvider {
        fn provider_kind(&self) -> fictil_core::AiProviderKind {
            fictil_core::AiProviderKind::OpenAiCompatible
        }
        async fn stream_chat(
            &self,
            _req: LlmRequest,
            _sink: StreamSink,
            _cancel: CancellationToken,
        ) -> Result<crate::provider::LlmResponse, AgentError> {
            panic!("LLM must not be called when image input is disabled")
        }
    }

    struct UnusedPrompter;

    #[async_trait]
    impl ApprovalPrompter for UnusedPrompter {
        async fn request_approval(
            &self,
            _req: ApprovalRequest,
        ) -> Result<ApprovalDecision, AgentError> {
            Ok(ApprovalDecision::Deny)
        }
    }

    #[tokio::test]
    async fn run_turn_rejects_screenshot_when_active_model_disables_image_input() {
        let mut settings = Settings::default();
        settings.ai = fictil_core::AiConfig::from_legacy(
            fictil_core::AiProviderKind::OpenAiCompatible,
            "test-vision-model",
            None,
        );
        let active_provider = settings
            .ai
            .providers
            .iter_mut()
            .find(|p| p.id == settings.ai.active_provider_id)
            .unwrap();
        let active_model = active_provider
            .models
            .iter_mut()
            .find(|m| m.id == settings.ai.active_model_id)
            .unwrap();
        active_model.inputs.image = false;

        let minimal_png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
            0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
        ];
        let orchestrator = CustomizerOrchestrator::new(CustomizerDeps {
            app_id: "vision01".into(),
            sandbox_dir: PathBuf::from("nonexistent-sandbox"),
            manifest: FictilManifest::sample_web("vision01", "VisionDemo"),
            settings,
            extra_env: HashMap::new(),
            driver: Arc::new(UnusedDriver),
            git_exe: PathBuf::from("git"),
            provider: Arc::new(FailIfCalledProvider),
            approval_prompter: Arc::new(UnusedPrompter),
            redactor: SecretRedactor::default(),
            config: CustomizerConfig::default(),
            event_sink: None,
        });

        let req = CustomizationTurnRequest {
            user_prompt: "Inspect screenshot".into(),
            screenshot_png_base64: Some(BASE64_STANDARD.encode(minimal_png)),
            picked_element: None,
            recent_backend_logs: Vec::new(),
            recent_browser_errors: Vec::new(),
            conversation_history: Vec::new(),
            ui_language: "en".into(),
        };
        let err = orchestrator
            .run_turn(req, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err.error, AgentError::InvalidConfig(_)));
        assert!(err.error.to_string().contains("image inputs"));
        assert!(!err.has_written_files);
        assert!(err.created_paths.is_empty());
    }
}
