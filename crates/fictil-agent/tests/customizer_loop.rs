use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use fictil_agent::{
    touches_dependency_manifest, AgentError, ApprovalDecision, ApprovalPrompter, ApprovalRequest,
    ChatMessage, ContentPart, CustomizationTurnRequest, CustomizerConfig, CustomizerDeps,
    CustomizerEvent, CustomizerOrchestrator, LlmProvider, LlmRequest, LlmResponse, LlmStreamEvent,
    Role, StreamSink, TokenUsage, ToolCall, MAX_DATA_BACKUP_BYTES, MAX_SCREENSHOT_PNG_BYTES,
};
use fictil_core::{AiProviderKind, FictilManifest, SecretRedactor, Settings, REDACTED_PLACEHOLDER};
use fictil_sandbox::{
    CommandOutput, CommandSpec, LaunchSpec, ProgressSink, RunningSandboxHandle,
    SandboxCapabilities, SandboxContext, SandboxDriver, SandboxError, SandboxHandleId,
};
use fictil_snapshot::SnapshotEngine;
use fictil_window::{BrowserErrorEntry, BrowserErrorKind, ElementRect, PickedElementInfo};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

const MINIMAL_PNG_BYTES: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // PNG signature
    0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, // IHDR length + type
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, // 1x1
    0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89,
];

struct FakeSandboxDriver;

#[async_trait]
impl SandboxDriver for FakeSandboxDriver {
    fn id(&self) -> &'static str {
        "fake-sandbox"
    }

    fn capabilities(&self) -> SandboxCapabilities {
        SandboxCapabilities {
            supports_hardlinks: true,
            supports_job_objects: true,
            supports_loopback_isolation: true,
            supports_gui_windows: false,
        }
    }

    async fn ensure_runtimes(
        &self,
        _spec: &fictil_core::RuntimeSpec,
        _progress: Option<ProgressSink>,
    ) -> Result<(), SandboxError> {
        Ok(())
    }

    async fn exec_command(
        &self,
        _ctx: &SandboxContext,
        _cmd: CommandSpec,
    ) -> Result<CommandOutput, SandboxError> {
        Ok(CommandOutput {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        })
    }

    async fn launch_app(
        &self,
        _ctx: &SandboxContext,
        _launch_spec: &LaunchSpec,
    ) -> Result<RunningSandboxHandle, SandboxError> {
        Err(SandboxError::InvalidConfig("not used".into()))
    }

    async fn list_pids(&self, _handle_id: &SandboxHandleId) -> Result<Vec<u32>, SandboxError> {
        Ok(Vec::new())
    }

    async fn terminate_tree(&self, _handle_id: &SandboxHandleId) -> Result<(), SandboxError> {
        Ok(())
    }
}

struct RecordingPrompter {
    decision: ApprovalDecision,
    requests: Mutex<Vec<ApprovalRequest>>,
}

impl RecordingPrompter {
    fn new(decision: ApprovalDecision) -> Arc<Self> {
        Arc::new(Self {
            decision,
            requests: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<ApprovalRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl ApprovalPrompter for RecordingPrompter {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError> {
        self.requests.lock().unwrap().push(req);
        Ok(self.decision)
    }
}

type LlmStepFn = Box<dyn FnOnce(&LlmRequest, &StreamSink, &CancellationToken) -> Result<LlmResponse, AgentError> + Send>;

struct ScriptedProvider {
    recorded_requests: Mutex<Vec<LlmRequest>>,
    steps: Mutex<VecDeque<LlmStepFn>>,
}

impl std::fmt::Debug for ScriptedProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptedProvider").finish()
    }
}

impl ScriptedProvider {
    fn from_responses(responses: Vec<LlmResponse>) -> Arc<Self> {
        let steps = responses
            .into_iter()
            .map(|resp| -> LlmStepFn { Box::new(move |_req, _sink, _cancel| Ok(resp)) })
            .collect();
        Arc::new(Self {
            recorded_requests: Mutex::new(Vec::new()),
            steps: Mutex::new(steps),
        })
    }

    fn from_steps(steps: Vec<LlmStepFn>) -> Arc<Self> {
        Arc::new(Self {
            recorded_requests: Mutex::new(Vec::new()),
            steps: Mutex::new(steps.into()),
        })
    }

    fn requests(&self) -> Vec<LlmRequest> {
        self.recorded_requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedProvider {
    fn provider_kind(&self) -> AiProviderKind {
        AiProviderKind::OpenAiCompatible
    }

    async fn stream_chat(
        &self,
        req: LlmRequest,
        sink: StreamSink,
        cancel: CancellationToken,
    ) -> Result<LlmResponse, AgentError> {
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        self.recorded_requests.lock().unwrap().push(req.clone());
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("ScriptedProvider ran out of steps");
        step(&req, &sink, &cancel)
    }
}

fn text_response(text: &str) -> LlmResponse {
    LlmResponse {
        text: text.to_string(),
        tool_calls: vec![],
        usage: TokenUsage::default(),
        stop_reason: Some("stop".into()),
        replay_parts: Vec::new(),
    }
}

fn tool_response(calls: Vec<ToolCall>) -> LlmResponse {
    LlmResponse {
        text: String::new(),
        tool_calls: calls,
        usage: TokenUsage::default(),
        stop_reason: Some("tool_calls".into()),
        replay_parts: Vec::new(),
    }
}

fn setup_sandbox(app_id: &str) -> (tempfile::TempDir, PathBuf, PathBuf, FictilManifest, SnapshotEngine) {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox_dir = tmp.path().join("sandbox");
    let ws = sandbox_dir.join("workspace");
    let userdata = sandbox_dir.join("userdata");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::create_dir_all(&userdata).unwrap();
    fs::write(ws.join("src/App.tsx"), "export function App() { return <button>Old</button>; }\n").unwrap();
    fs::write(ws.join("package.json"), r#"{"name":"demo","version":"1.0.0"}"#).unwrap();
    fs::write(ws.join(".env"), "API_KEY=sk-top-secret-env-999999\n").unwrap();
    fs::write(userdata.join("state.json"), r#"{"theme":"light"}"#).unwrap();

    let manifest = FictilManifest::sample_web(app_id, "CustomizerDemo");
    manifest.save(&sandbox_dir.join("fictil.manifest.json")).unwrap();
    let engine = SnapshotEngine::new(sandbox_dir.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    engine.commit_snapshot("Initial import").unwrap();

    (tmp, sandbox_dir, ws, manifest, engine)
}

fn base_request(user_prompt: &str) -> CustomizationTurnRequest {
    CustomizationTurnRequest {
        user_prompt: user_prompt.to_string(),
        screenshot_png_base64: None,
        picked_element: None,
        recent_backend_logs: vec![],
        recent_browser_errors: vec![],
        conversation_history: vec![],
        ui_language: "zh-CN".to_string(),
    }
}

#[tokio::test]
async fn qa_turn_without_file_writes_skips_backup_and_snapshot() {
    let (_tmp, sandbox_dir, _ws, manifest, engine) = setup_sandbox("qa000001");
    assert_eq!(engine.list_snapshots().unwrap().len(), 1);

    let provider = ScriptedProvider::from_responses(vec![text_response(
        "The button is rendered in src/App.tsx.",
    )]);
    let events = Arc::new(Mutex::new(Vec::<CustomizerEvent>::new()));
    let events_sink = Arc::clone(&events);
    let orchestrator = CustomizerOrchestrator::new(CustomizerDeps {
        app_id: manifest.id.clone(),
        sandbox_dir,
        manifest,
        settings: Settings::default(),
        extra_env: HashMap::new(),
        driver: Arc::new(FakeSandboxDriver),
        git_exe: PathBuf::from("git"),
        provider,
        approval_prompter: RecordingPrompter::new(ApprovalDecision::Deny),
        redactor: SecretRedactor::default(),
        config: CustomizerConfig::default(),
        event_sink: Some(Arc::new(move |ev| {
            events_sink.lock().unwrap().push(ev);
        })),
    });

    let outcome = orchestrator
        .run_turn(base_request("Where is the button defined?"), CancellationToken::new())
        .await
        .unwrap();

    assert!(outcome.data_backup.is_none());
    assert!(outcome.snapshot.is_none());
    assert!(outcome.modified_paths.is_empty());
    assert!(outcome.created_paths.is_empty());
    assert!(!outcome.deps_changed);
    assert!(!outcome.manifest_changed);
    assert_eq!(outcome.assistant_text, "The button is rendered in src/App.tsx.");
    assert_eq!(engine.list_snapshots().unwrap().len(), 1);
    assert!(
        !events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, CustomizerEvent::PreWriteBackup { .. } | CustomizerEvent::SnapshotCommitted { .. }))
    );
}

#[tokio::test]
async fn edit_turn_sends_multimodal_png_element_redacted_logs_and_triggers_pre_write_backup_then_commit() {
    let (_tmp, sandbox_dir, ws, manifest, engine) = setup_sandbox("edit0001");
    let pre_edit_rev = engine.list_snapshots().unwrap()[0].rev.clone();
    let secret = "sk-live-secret-token-778899";
    let png_b64 = BASE64_STANDARD.encode(MINIMAL_PNG_BYTES);

    let mut style = BTreeMap::new();
    style.insert("color".to_string(), "rgb(0, 0, 0)".to_string());
    let picked = PickedElementInfo {
        selector: "#hero > button.primary".to_string(),
        tag_name: "button".to_string(),
        text: "Old".to_string(),
        rect: ElementRect {
            x: 10.0,
            y: 20.0,
            width: 120.0,
            height: 40.0,
        },
        computed_style: style,
        framework_hint: Some("react".to_string()),
        page_url: Some("http://127.0.0.1:3000/".to_string()),
    };

    let provider = ScriptedProvider::from_responses(vec![
        tool_response(vec![ToolCall {
            id: "call_patch_1".into(),
            name: "patch_file".into(),
            arguments: json!({
                "path": "src/App.tsx",
                "find": "Old",
                "replace": "New"
            }),
        }]),
        text_response(&format!("Updated button text; ignored leaked token {secret}")),
    ]);

    let events = Arc::new(Mutex::new(Vec::<CustomizerEvent>::new()));
    let events_sink = Arc::clone(&events);
    let orchestrator = CustomizerOrchestrator::new(CustomizerDeps {
        app_id: manifest.id.clone(),
        sandbox_dir: sandbox_dir.clone(),
        manifest,
        settings: Settings::default(),
        extra_env: HashMap::new(),
        driver: Arc::new(FakeSandboxDriver),
        git_exe: PathBuf::from("git"),
        provider: provider.clone(),
        approval_prompter: RecordingPrompter::new(ApprovalDecision::Deny),
        redactor: SecretRedactor::new([secret.to_string()]),
        config: CustomizerConfig::default(),
        event_sink: Some(Arc::new(move |ev| {
            events_sink.lock().unwrap().push(ev);
        })),
    });

    let req = CustomizationTurnRequest {
        user_prompt: "Change button text to New".into(),
        screenshot_png_base64: Some(png_b64.clone()),
        picked_element: Some(picked),
        recent_backend_logs: vec![format!("backend auth header Bearer {secret}")],
        recent_browser_errors: vec![BrowserErrorEntry {
            kind: BrowserErrorKind::NetworkError,
            message: format!("fetch failed with key={secret}"),
            source: Some("http://127.0.0.1:3000/api".into()),
            status: Some(401),
            timestamp_ms: 1700000000000,
        }],
        conversation_history: vec![],
        ui_language: "zh-CN".into(),
    };

    let outcome = orchestrator
        .run_turn(req, CancellationToken::new())
        .await
        .unwrap();

    // Verify multimodal image, picked selector, and secret redaction reached the LLM.
    let first_req = &provider.requests()[0];
    let user_msg = &first_req.messages[0];
    assert!(user_msg
        .parts
        .iter()
        .any(|p| matches!(p, ContentPart::ImagePngBase64 { data } if data == &png_b64)));
    let user_text = user_msg
        .parts
        .iter()
        .filter_map(|p| match p {
            ContentPart::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(user_text.contains("#hero > button.primary"));
    assert!(user_text.contains(REDACTED_PLACEHOLDER));
    assert!(!user_text.contains(secret));

    // Verify file edit applied and summary redacted.
    assert!(fs::read_to_string(ws.join("src/App.tsx"))
        .unwrap()
        .contains("New"));
    assert!(!outcome.assistant_text.contains(secret));
    assert!(outcome.assistant_text.contains(REDACTED_PLACEHOLDER));

    // Verify pre-write backup captured pre-edit userdata/state.json and precedes commit.
    let backup = outcome.data_backup.expect("expected pre-write backup");
    assert!(backup.created);
    assert_eq!(backup.rev, pre_edit_rev);
    assert_eq!(
        fs::read_to_string(backup.backup_dir.join("userdata/state.json")).unwrap(),
        r#"{"theme":"light"}"#
    );

    let snap = outcome.snapshot.expect("expected committed snapshot");
    assert!(!snap.summary.contains(secret));
    assert!(snap.summary.contains(REDACTED_PLACEHOLDER));
    assert_eq!(outcome.modified_paths, vec![PathBuf::from("src/App.tsx")]);

    let snaps = engine.list_snapshots().unwrap();
    assert_eq!(snaps.len(), 2);
    let old_snap = snaps.iter().find(|s| s.rev == pre_edit_rev).unwrap();
    let new_snap = snaps.iter().find(|s| s.rev == snap.rev).unwrap();
    assert!(old_snap.has_data_backup);
    assert!(!new_snap.has_data_backup);

    let recorded = events.lock().unwrap();
    let backup_idx = recorded
        .iter()
        .position(|e| matches!(e, CustomizerEvent::PreWriteBackup { .. }))
        .unwrap();
    let commit_idx = recorded
        .iter()
        .position(|e| matches!(e, CustomizerEvent::SnapshotCommitted { .. }))
        .unwrap();
    assert!(backup_idx < commit_idx);
}

#[tokio::test]
async fn oversized_runtime_data_over_50mib_skips_backup_gracefully_and_still_commits_edit() {
    let (_tmp, sandbox_dir, ws, manifest, engine) = setup_sandbox("size0001");
    fs::write(sandbox_dir.join("userdata/blob.bin"), vec![1u8; 2048]).unwrap();

    let provider = ScriptedProvider::from_responses(vec![
        tool_response(vec![ToolCall {
            id: "call_patch_pkg".into(),
            name: "patch_file".into(),
            arguments: json!({
                "path": "package.json",
                "find": "1.0.0",
                "replace": "1.0.1"
            }),
        }]),
        text_response("Bumped version in package.json."),
    ]);

    let cfg = CustomizerConfig {
        max_data_backup_bytes: 1024,
        ..CustomizerConfig::default()
    };
    assert_eq!(CustomizerConfig::default().max_data_backup_bytes, MAX_DATA_BACKUP_BYTES);
    assert_eq!(MAX_SCREENSHOT_PNG_BYTES, 8 * 1024 * 1024);

    let orchestrator = CustomizerOrchestrator::new(CustomizerDeps {
        app_id: manifest.id.clone(),
        sandbox_dir,
        manifest,
        settings: Settings::default(),
        extra_env: HashMap::new(),
        driver: Arc::new(FakeSandboxDriver),
        git_exe: PathBuf::from("git"),
        provider,
        approval_prompter: RecordingPrompter::new(ApprovalDecision::Deny),
        redactor: SecretRedactor::default(),
        config: cfg,
        event_sink: None,
    });

    let outcome = orchestrator
        .run_turn(base_request("Bump package version"), CancellationToken::new())
        .await
        .unwrap();

    let backup = outcome.data_backup.expect("expected skipped backup result");
    assert!(!backup.created);
    assert!(backup.skipped_reason.is_some());
    assert!(outcome.snapshot.is_some());
    assert!(outcome.deps_changed);
    assert!(fs::read_to_string(ws.join("package.json"))
        .unwrap()
        .contains("1.0.1"));
    assert_eq!(engine.list_snapshots().unwrap().len(), 2);
}

#[tokio::test]
async fn cancelled_mid_edit_preserves_created_paths_for_safe_rollback() {
    let (_tmp, sandbox_dir, ws, manifest, engine) = setup_sandbox("canc0001");
    let initial_rev = engine.list_snapshots().unwrap()[0].rev.clone();
    fs::write(ws.join("user_notes.txt"), "keep-user-notes").unwrap();

    let cancel = CancellationToken::new();
    let cancel_in_step = cancel.clone();
    let provider = ScriptedProvider::from_steps(vec![
        Box::new(|_req, _sink, _cancel| {
            Ok(tool_response(vec![ToolCall {
                id: "call_write".into(),
                name: "write_file".into(),
                arguments: json!({
                    "path": "src/ai_added.tsx",
                    "content": "export const AiAdded = () => null;\n"
                }),
            }]))
        }),
        Box::new(move |_req, _sink, _cancel| {
            cancel_in_step.cancel();
            Err(AgentError::Cancelled)
        }),
    ]);

    let orchestrator = CustomizerOrchestrator::new(CustomizerDeps {
        app_id: manifest.id.clone(),
        sandbox_dir,
        manifest: manifest.clone(),
        settings: Settings::default(),
        extra_env: HashMap::new(),
        driver: Arc::new(FakeSandboxDriver),
        git_exe: PathBuf::from("git"),
        provider,
        approval_prompter: RecordingPrompter::new(ApprovalDecision::Deny),
        redactor: SecretRedactor::default(),
        config: CustomizerConfig::default(),
        event_sink: None,
    });

    let err = orchestrator
        .run_turn(base_request("Add a new component"), cancel)
        .await
        .unwrap_err();
    assert!(matches!(err.error, AgentError::Cancelled));
    assert!(err.has_written_files);
    assert_eq!(err.created_paths, vec![PathBuf::from("src/ai_added.tsx")]);
    assert!(ws.join("src/ai_added.tsx").exists());

    engine
        .rollback(&initial_rev, &manifest, false, &err.created_paths)
        .unwrap();
    assert!(!ws.join("src/ai_added.tsx").exists());
    assert_eq!(
        fs::read_to_string(ws.join("user_notes.txt")).unwrap(),
        "keep-user-notes"
    );
}

#[tokio::test]
async fn customizer_enforces_policy_gate_blocking_env_read_and_requiring_yellow_approval() {
    let (_tmp, sandbox_dir, ws, manifest, _engine) = setup_sandbox("gate0001");
    fs::write(ws.join("src/a.tmp"), "a").unwrap();
    fs::write(ws.join("src/b.tmp"), "b").unwrap();

    let prompter = RecordingPrompter::new(ApprovalDecision::Deny);
    let provider = ScriptedProvider::from_responses(vec![
        tool_response(vec![
            ToolCall {
                id: "call_env".into(),
                name: "read_file".into(),
                arguments: json!({ "path": ".env" }),
            },
            ToolCall {
                id: "call_bulk_del".into(),
                name: "delete_file".into(),
                arguments: json!({ "paths": ["src/a.tmp", "src/b.tmp"] }),
            },
        ]),
        text_response("Blocked from reading secrets and batch delete denied."),
    ]);

    let orchestrator = CustomizerOrchestrator::new(CustomizerDeps {
        app_id: manifest.id.clone(),
        sandbox_dir,
        manifest,
        settings: Settings::default(),
        extra_env: HashMap::new(),
        driver: Arc::new(FakeSandboxDriver),
        git_exe: PathBuf::from("git"),
        provider: provider.clone(),
        approval_prompter: prompter.clone(),
        redactor: SecretRedactor::default(),
        config: CustomizerConfig::default(),
        event_sink: None,
    });

    let outcome = orchestrator
        .run_turn(base_request("Inspect .env and clean up temp files"), CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(prompter.requests().len(), 1);
    assert_eq!(prompter.requests()[0].action_kind, "bulk_delete");
    assert!(ws.join("src/a.tmp").exists());
    assert!(ws.join("src/b.tmp").exists());
    assert!(outcome.snapshot.is_none());
    assert!(outcome.data_backup.is_none());

    // Confirm the LLM received policy error results and never got .env contents.
    let second_req = &provider.requests()[1];
    let tool_msg = second_req.messages.last().unwrap();
    let results: Vec<_> = tool_msg
        .parts
        .iter()
        .filter_map(|p| match p {
            ContentPart::ToolResult(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 2);
    assert!(results[0].is_error);
    assert!(!results[0].content.contains("sk-top-secret-env-999999"));
    assert!(results[1].is_error);
}

#[test]
fn touches_dependency_manifest_matches_known_manifests() {
    assert!(touches_dependency_manifest(&["package.json".into()]));
    assert!(touches_dependency_manifest(&["frontend/pnpm-lock.yaml".into()]));
    assert!(touches_dependency_manifest(&[r"api\requirements.txt".into()]));
    assert!(touches_dependency_manifest(&["pyproject.toml".into()]));
    assert!(touches_dependency_manifest(&["uv.lock".into()]));
    assert!(!touches_dependency_manifest(&["src/App.tsx".into(), "README.md".into()]));
}

#[tokio::test]
async fn rejects_invalid_screenshot_png_before_calling_llm() {
    let (_tmp, sandbox_dir, _ws, manifest, _engine) = setup_sandbox("png00001");
    let provider = ScriptedProvider::from_responses(vec![]);
    let orchestrator = CustomizerOrchestrator::new(CustomizerDeps {
        app_id: manifest.id.clone(),
        sandbox_dir,
        manifest,
        settings: Settings::default(),
        extra_env: HashMap::new(),
        driver: Arc::new(FakeSandboxDriver),
        git_exe: PathBuf::from("git"),
        provider: provider.clone(),
        approval_prompter: RecordingPrompter::new(ApprovalDecision::Deny),
        redactor: SecretRedactor::default(),
        config: CustomizerConfig::default(),
        event_sink: None,
    });

    let mut req = base_request("Look at this image");
    req.screenshot_png_base64 = Some(BASE64_STANDARD.encode(b"not-a-png-payload"));
    let err = orchestrator
        .run_turn(req, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(err.error, AgentError::InvalidConfig(_)));
    assert!(!err.has_written_files);
    assert!(err.created_paths.is_empty());
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn pre_write_hook_failure_aborts_mutation_without_touching_disk_and_retries() {
    use fictil_agent::{ToolPolicyGate, WorkspaceToolbox};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, sandbox_dir, ws, manifest, _engine) = setup_sandbox("hook0001");
    let policy = Arc::new(ToolPolicyGate::new(
        sandbox_dir.clone(),
        manifest.id.clone(),
        RecordingPrompter::new(ApprovalDecision::Deny),
    ));
    let ctx = SandboxContext {
        app_id: manifest.id.clone(),
        sandbox_dir,
        manifest,
        settings: Settings::default(),
        extra_env: HashMap::new(),
    };
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_hook = Arc::clone(&attempts);
    let toolbox = WorkspaceToolbox::new(
        policy,
        Arc::new(FakeSandboxDriver),
        ctx,
        SecretRedactor::default(),
    )
    .with_before_first_write(Arc::new(move || {
        let n = attempts_hook.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Err(AgentError::ToolExecution("transient backup failure".into()))
        } else {
            Ok(())
        }
    }));

    // First write fails inside hook: file must NOT be created and hook must not be marked ran.
    let err = toolbox
        .execute(
            "write_file",
            json!({ "path": "src/new.tsx", "content": "export const X = 1;" }),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("transient backup failure"));
    assert!(!ws.join("src/new.tsx").exists());
    assert!(!toolbox.has_written_files());
    assert!(toolbox.modified_paths().is_empty());

    // Second write retries the hook, succeeds, and records both created & modified paths.
    toolbox
        .execute(
            "write_file",
            json!({ "path": "src/new.tsx", "content": "export const X = 1;" }),
        )
        .await
        .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(ws.join("src/new.tsx").exists());
    assert!(toolbox.has_written_files());
    assert_eq!(toolbox.created_paths(), vec![PathBuf::from("src/new.tsx")]);
    assert_eq!(toolbox.modified_paths(), vec![PathBuf::from("src/new.tsx")]);
}

#[tokio::test]
async fn edit_manifest_sets_manifest_changed_and_commits_snapshot() {
    let (_tmp, sandbox_dir, _ws, manifest, engine) = setup_sandbox("mani0001");
    let mut updated = manifest.clone();
    updated.window.title = "Updated Title".into();

    let provider = ScriptedProvider::from_responses(vec![
        tool_response(vec![ToolCall {
            id: "call_manifest".into(),
            name: "write_manifest".into(),
            arguments: json!({ "manifest": updated }),
        }]),
        text_response("Updated manifest title."),
    ]);

    let orchestrator = CustomizerOrchestrator::new(CustomizerDeps {
        app_id: manifest.id.clone(),
        sandbox_dir: sandbox_dir.clone(),
        manifest,
        settings: Settings::default(),
        extra_env: HashMap::new(),
        driver: Arc::new(FakeSandboxDriver),
        git_exe: PathBuf::from("git"),
        provider,
        approval_prompter: RecordingPrompter::new(ApprovalDecision::Deny),
        redactor: SecretRedactor::default(),
        config: CustomizerConfig::default(),
        event_sink: None,
    });

    let outcome = orchestrator
        .run_turn(base_request("Rename window title"), CancellationToken::new())
        .await
        .unwrap();
    assert!(outcome.manifest_changed);
    assert!(outcome.modified_paths.is_empty());
    assert!(outcome.data_backup.is_some());
    assert!(outcome.snapshot.is_some());
    assert_eq!(engine.list_snapshots().unwrap().len(), 2);
}

#[tokio::test]
async fn history_redacts_secrets_inside_tool_call_arguments() {
    let (_tmp, sandbox_dir, _ws, manifest, _engine) = setup_sandbox("hist0001");
    let secret = "sk-history-toolcall-secret-556677";

    let provider = ScriptedProvider::from_responses(vec![text_response("Done.")]);
    let orchestrator = CustomizerOrchestrator::new(CustomizerDeps {
        app_id: manifest.id.clone(),
        sandbox_dir,
        manifest,
        settings: Settings::default(),
        extra_env: HashMap::new(),
        driver: Arc::new(FakeSandboxDriver),
        git_exe: PathBuf::from("git"),
        provider: provider.clone(),
        approval_prompter: RecordingPrompter::new(ApprovalDecision::Deny),
        redactor: SecretRedactor::new([secret.to_string()]),
        config: CustomizerConfig::default(),
        event_sink: None,
    });

    let mut req = base_request("Continue");
    req.conversation_history = vec![ChatMessage {
        role: Role::Assistant,
        parts: vec![ContentPart::ToolCall(ToolCall {
            id: format!("call_{secret}"),
            name: "write_file".into(),
            arguments: json!({
                "path": "src/App.tsx",
                "content": format!("const token = '{secret}';"),
                "nested": [format!("bearer {secret}")],
                format!("key_{secret}"): "val"
            }),
        })],
    }];

    orchestrator
        .run_turn(req, CancellationToken::new())
        .await
        .unwrap();

    let sent_req = &provider.requests()[0];
    let serialized = serde_json::to_string(&sent_req.messages[0]).unwrap();
    assert!(!serialized.contains(secret));
    assert!(serialized.contains(REDACTED_PLACEHOLDER));
    let ContentPart::ToolCall(call) = &sent_req.messages[0].parts[0] else {
        panic!("expected ToolCall part");
    };
    assert_eq!(call.id, format!("call_{REDACTED_PLACEHOLDER}"));
    assert_eq!(
        call.arguments.get("content").and_then(|v| v.as_str()),
        Some(format!("const token = '{REDACTED_PLACEHOLDER}';").as_str())
    );
    assert_eq!(
        call.arguments["nested"][0].as_str(),
        Some(format!("bearer {REDACTED_PLACEHOLDER}").as_str())
    );
    assert!(call.arguments.get(format!("key_{REDACTED_PLACEHOLDER}")).is_some());
}

#[tokio::test]
async fn streaming_ai_text_delta_redacts_secret_split_across_chunks() {
    let (_tmp, sandbox_dir, _ws, manifest, _engine) = setup_sandbox("splt0001");
    let secret = "sk-split-secret-12345";
    let events = Arc::new(Mutex::new(Vec::<CustomizerEvent>::new()));
    let events_sink = Arc::clone(&events);

    let provider = ScriptedProvider::from_steps(vec![Box::new(move |_req, sink, _cancel| {
        sink(LlmStreamEvent::TextDelta("token=".into()));
        sink(LlmStreamEvent::TextDelta("sk-split-".into()));
        sink(LlmStreamEvent::TextDelta("secret-12345".into()));
        sink(LlmStreamEvent::TextDelta(" done".into()));
        sink(LlmStreamEvent::Done);
        Ok(text_response(&format!("token={secret} done")))
    })]);

    let orchestrator = CustomizerOrchestrator::new(CustomizerDeps {
        app_id: manifest.id.clone(),
        sandbox_dir,
        manifest,
        settings: Settings::default(),
        extra_env: HashMap::new(),
        driver: Arc::new(FakeSandboxDriver),
        git_exe: PathBuf::from("git"),
        provider,
        approval_prompter: RecordingPrompter::new(ApprovalDecision::Deny),
        redactor: SecretRedactor::new([secret.to_string()]),
        config: CustomizerConfig::default(),
        event_sink: Some(Arc::new(move |ev| {
            events_sink.lock().unwrap().push(ev);
        })),
    });

    let outcome = orchestrator
        .run_turn(base_request("Show status"), CancellationToken::new())
        .await
        .unwrap();

    let deltas: Vec<String> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|ev| match ev {
            CustomizerEvent::AiTextDelta { delta } => Some(delta.clone()),
            _ => None,
        })
        .collect();
    for delta in &deltas {
        assert!(!delta.contains("sk-split-"), "leaked fragment in {delta:?}");
        assert!(!delta.contains("secret-12345"), "leaked fragment in {delta:?}");
        assert!(!delta.contains(secret), "leaked full secret in {delta:?}");
    }
    assert_eq!(deltas.concat(), format!("token={REDACTED_PLACEHOLDER} done"));
    assert_eq!(outcome.assistant_text, format!("token={REDACTED_PLACEHOLDER} done"));
}
