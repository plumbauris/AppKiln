use async_trait::async_trait;
use fictil_agent::{
    load_approved_start, matches_approved_start, save_approved_start, AgentError, ApprovalDecision,
    ApprovalRequest, ChatMessage, ContentPart, LlmProvider, LlmRequest, LlmResponse, LlmStreamEvent,
    Role, StreamSink, StudioAppSandboxTarget, StudioAssistantConfig, StudioAssistantDeps,
    StudioAssistantEvent, StudioAssistantOrchestrator, StudioAssistantTurnRequest,
    StudioHostActions, StudioImportAppRequest, StudioScopedApprovalPrompter, StudioStartedJobRef,
    TokenUsage, ToolCall,
};
use fictil_core::{
    AiProviderKind, AppState, FictilManifest, ManifestCommand, SecretRedactor, Settings,
    REDACTED_PLACEHOLDER,
};
use fictil_sandbox::{
    CommandOutput, CommandSpec, LaunchSpec, ProgressSink, RunningSandboxHandle,
    SandboxCapabilities, SandboxContext, SandboxDriver, SandboxError, SandboxHandleId,
};
use fictil_snapshot::SnapshotEngine;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

struct FakeSandboxDriver {
    exec_calls: Mutex<Vec<CommandSpec>>,
}

impl FakeSandboxDriver {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            exec_calls: Mutex::new(Vec::new()),
        })
    }

    fn exec_calls(&self) -> Vec<CommandSpec> {
        self.exec_calls.lock().unwrap().clone()
    }
}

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
        cmd: CommandSpec,
    ) -> Result<CommandOutput, SandboxError> {
        self.exec_calls.lock().unwrap().push(cmd);
        Ok(CommandOutput {
            exit_code: 0,
            stdout: "ok".into(),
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

type LlmStepFn =
    Box<dyn FnOnce(&LlmRequest, &StreamSink, &CancellationToken) -> Result<LlmResponse, AgentError> + Send>;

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
            .map(|resp| -> LlmStepFn { Box::new(move |_req, sink, _cancel| {
                if !resp.text.is_empty() {
                    sink(LlmStreamEvent::TextDelta(resp.text.clone()));
                }
                sink(LlmStreamEvent::Done);
                Ok(resp)
            }) })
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

fn call(id: &str, name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        name: name.to_string(),
        arguments,
    }
}

fn extract_tool_results(req: &LlmRequest) -> HashMap<String, (String, bool)> {
    let mut out = HashMap::new();
    for msg in &req.messages {
        if msg.role == Role::Tool {
            for part in &msg.parts {
                if let ContentPart::ToolResult(r) = part {
                    out.insert(r.call_id.clone(), (r.content.clone(), r.is_error));
                }
            }
        }
    }
    out
}

struct RecordingScopedPrompter {
    decisions: Mutex<VecDeque<ApprovalDecision>>,
    default_decision: ApprovalDecision,
    recorded: Mutex<Vec<(String, ApprovalRequest)>>,
}

impl RecordingScopedPrompter {
    fn with_decisions(decisions: Vec<ApprovalDecision>, default_decision: ApprovalDecision) -> Arc<Self> {
        Arc::new(Self {
            decisions: Mutex::new(decisions.into()),
            default_decision,
            recorded: Mutex::new(Vec::new()),
        })
    }

    fn uniform(decision: ApprovalDecision) -> Arc<Self> {
        Self::with_decisions(vec![], decision)
    }

    fn recorded(&self) -> Vec<(String, ApprovalRequest)> {
        self.recorded.lock().unwrap().clone()
    }
}

#[async_trait]
impl StudioScopedApprovalPrompter for RecordingScopedPrompter {
    async fn request_scoped_approval(
        &self,
        scope_key: &str,
        req: ApprovalRequest,
    ) -> Result<ApprovalDecision, AgentError> {
        self.recorded
            .lock()
            .unwrap()
            .push((scope_key.to_string(), req));
        Ok(self
            .decisions
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(self.default_decision))
    }
}

#[derive(Default)]
struct MockHostActions {
    sandboxes: Mutex<HashMap<String, StudioAppSandboxTarget>>,
    busy_apps: Mutex<HashMap<String, String>>,
    delete_sandbox_on_uninstall: Mutex<bool>,
    secret_to_leak: Option<String>,
    imported_requests: Mutex<Vec<StudioImportAppRequest>>,
    network_updates: Mutex<Vec<(Option<String>, Option<bool>)>>,
    uninstalled: Mutex<Vec<String>>,
    rebuilt: Mutex<Vec<String>>,
    stopped: Mutex<Vec<String>>,
    launched: Mutex<Vec<String>>,
}

impl MockHostActions {
    fn new(secret_to_leak: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            secret_to_leak: secret_to_leak.map(str::to_string),
            ..Self::default()
        })
    }

    fn register_sandbox(&self, target: StudioAppSandboxTarget) {
        self.sandboxes
            .lock()
            .unwrap()
            .insert(target.app_id.clone(), target);
    }

    fn set_busy(&self, app_id: &str, reason: &str) {
        self.busy_apps
            .lock()
            .unwrap()
            .insert(app_id.to_string(), reason.to_string());
    }

    fn set_delete_sandbox_on_uninstall(&self, enabled: bool) {
        *self.delete_sandbox_on_uninstall.lock().unwrap() = enabled;
    }
}

#[async_trait]
impl StudioHostActions for MockHostActions {
    async fn list_apps(&self) -> Result<Value, AgentError> {
        let token = self.secret_to_leak.as_deref().unwrap_or("none");
        Ok(json!({
            "apps": [
                { "id": "app_a", "name": "Demo A", "note": format!("token={token}") }
            ]
        }))
    }

    async fn get_app_diagnostics(&self, app_id: &str, log_lines: usize) -> Result<Value, AgentError> {
        let token = self.secret_to_leak.as_deref().unwrap_or("none");
        Ok(json!({
            "app_id": app_id,
            "log_lines": log_lines,
            "logs": [format!("Authorization: Bearer {token}")]
        }))
    }

    async fn get_environment_status(&self) -> Result<Value, AgentError> {
        let token = self.secret_to_leak.as_deref().unwrap_or("none");
        Ok(json!({
            "uv": true,
            "node": true,
            "pnpm": true,
            "proxy_token": token
        }))
    }

    async fn list_curated_recipes(&self) -> Result<Value, AgentError> {
        let token = self.secret_to_leak.as_deref().unwrap_or("none");
        Ok(json!({
            "recipes": [
                { "id": "recipe-demo", "summary": format!("secret={token}") }
            ]
        }))
    }

    async fn import_app(&self, req: StudioImportAppRequest) -> Result<StudioStartedJobRef, AgentError> {
        self.imported_requests.lock().unwrap().push(req);
        Ok(StudioStartedJobRef {
            app_id: "imported_app".into(),
            job_id: "job-001".into(),
        })
    }

    async fn retry_app_onboarding(&self, app_id: &str) -> Result<StudioStartedJobRef, AgentError> {
        Ok(StudioStartedJobRef {
            app_id: app_id.to_string(),
            job_id: "job-retry-001".into(),
        })
    }

    async fn launch_app(&self, app_id: &str) -> Result<Value, AgentError> {
        self.launched.lock().unwrap().push(app_id.to_string());
        Ok(json!({ "app_id": app_id, "status": "running" }))
    }

    async fn stop_app(&self, app_id: &str) -> Result<Value, AgentError> {
        self.stopped.lock().unwrap().push(app_id.to_string());
        Ok(json!({ "app_id": app_id, "status": "stopped" }))
    }

    async fn rebuild_app(&self, app_id: &str) -> Result<Value, AgentError> {
        self.rebuilt.lock().unwrap().push(app_id.to_string());
        Ok(json!({ "app_id": app_id, "status": "rebuilt" }))
    }

    async fn install_runtime(&self, kind: &str) -> Result<Value, AgentError> {
        Ok(json!({ "kind": kind, "status": "installed" }))
    }

    async fn update_network_settings(
        &self,
        mirror_preset: Option<String>,
        inherit_system_proxy: Option<bool>,
    ) -> Result<Value, AgentError> {
        self.network_updates
            .lock()
            .unwrap()
            .push((mirror_preset.clone(), inherit_system_proxy));
        Ok(json!({
            "mirror_preset": mirror_preset,
            "inherit_system_proxy": inherit_system_proxy
        }))
    }

    async fn uninstall_app(&self, app_id: &str) -> Result<Value, AgentError> {
        if *self.delete_sandbox_on_uninstall.lock().unwrap() {
            if let Some(target) = self.sandboxes.lock().unwrap().remove(app_id) {
                if target.sandbox_dir.exists() {
                    fs::remove_dir_all(&target.sandbox_dir).map_err(|e| {
                        AgentError::ToolExecution(format!(
                            "failed to remove sandbox for '{app_id}': {e}"
                        ))
                    })?;
                }
            }
        }
        self.uninstalled.lock().unwrap().push(app_id.to_string());
        Ok(json!({ "app_id": app_id, "status": "uninstalled" }))
    }

    async fn resolve_app_sandbox(
        &self,
        app_id: &str,
        for_write_or_exec: bool,
    ) -> Result<StudioAppSandboxTarget, AgentError> {
        if for_write_or_exec {
            if let Some(reason) = self.busy_apps.lock().unwrap().get(app_id) {
                return Err(AgentError::ToolExecution(format!(
                    "app '{app_id}' is busy: {reason}"
                )));
            }
        }
        self.sandboxes
            .lock()
            .unwrap()
            .get(app_id)
            .cloned()
            .ok_or_else(|| AgentError::ToolExecution(format!("unknown app '{app_id}'")))
    }
}

fn setup_app_sandbox(
    app_id: &str,
    name: &str,
    app_state: AppState,
    secret_to_redact: Option<&str>,
) -> (tempfile::TempDir, StudioAppSandboxTarget, SnapshotEngine) {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox_dir = tmp.path().join(app_id);
    let ws = sandbox_dir.join("workspace");
    let userdata = sandbox_dir.join("userdata");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::create_dir_all(&userdata).unwrap();
    let file_body = match secret_to_redact {
        Some(sec) => format!("export const note = \"hello {sec}\";\n"),
        None => "export const note = \"hello world\";\n".to_string(),
    };
    fs::write(ws.join("src/index.ts"), file_body).unwrap();
    fs::write(userdata.join("state.json"), r#"{"ok":true}"#).unwrap();

    let manifest = FictilManifest::sample_web(app_id, name);
    manifest.save(&sandbox_dir.join("fictil.manifest.json")).unwrap();
    let engine = SnapshotEngine::new(sandbox_dir.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    engine.commit_snapshot("Initial import").unwrap();

    let redactor = match secret_to_redact {
        Some(sec) => SecretRedactor::new([sec.to_string()]),
        None => SecretRedactor::default(),
    };
    let target = StudioAppSandboxTarget {
        app_id: app_id.to_string(),
        app_name: name.to_string(),
        app_state,
        sandbox_dir,
        manifest,
        extra_env: HashMap::new(),
        redactor,
    };
    (tmp, target, engine)
}

fn base_req(prompt: &str) -> StudioAssistantTurnRequest {
    StudioAssistantTurnRequest {
        user_prompt: prompt.to_string(),
        focused_app_id: None,
        focused_app_diagnostics: None,
        conversation_history: vec![ChatMessage {
            role: Role::User,
            parts: vec![ContentPart::Text("hi".into())],
        }],
        ui_language: "zh-CN".into(),
    }
}

fn build_orchestrator(
    provider: Arc<dyn LlmProvider>,
    host: Arc<dyn StudioHostActions>,
    prompter: Arc<dyn StudioScopedApprovalPrompter>,
    driver: Arc<dyn SandboxDriver>,
    redactor: SecretRedactor,
) -> (StudioAssistantOrchestrator, Arc<Mutex<Vec<StudioAssistantEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_sink = Arc::clone(&events);
    let orchestrator = StudioAssistantOrchestrator::new(StudioAssistantDeps {
        settings: Settings::default(),
        driver,
        git_exe: PathBuf::from("git"),
        provider,
        host,
        approval_prompter: prompter,
        redactor,
        config: StudioAssistantConfig::default(),
        event_sink: Some(Arc::new(move |ev| {
            events_sink.lock().unwrap().push(ev);
        })),
    });
    (orchestrator, events)
}

#[tokio::test]
async fn read_only_tools_run_without_approval_and_redact_secrets() {
    let global_secret = "sk-global-secret-11223344";
    let app_secret = "sk-app-local-secret-55667788";
    let (_tmp, target, _engine) =
        setup_app_sandbox("app_a", "Demo A", AppState::Installed, Some(app_secret));
    let host = MockHostActions::new(Some(global_secret));
    host.register_sandbox(target);

    let provider = ScriptedProvider::from_responses(vec![
        tool_response(vec![
            call("c1", "list_apps", json!({})),
            call("c2", "get_app_diagnostics", json!({ "app_id": "app_a", "log_lines": 50 })),
            call("c3", "get_environment_status", json!({})),
            call("c4", "list_curated_recipes", json!({})),
            call("c5", "app_read_file", json!({ "app_id": "app_a", "path": "src/index.ts" })),
        ]),
        text_response("All read-only tools completed."),
    ]);
    let prompter = RecordingScopedPrompter::uniform(ApprovalDecision::Deny);
    let (orch, events) = build_orchestrator(
        provider.clone(),
        host,
        prompter.clone(),
        FakeSandboxDriver::new(),
        SecretRedactor::new([global_secret.to_string()]),
    );

    let outcome = orch
        .run_turn(base_req("Inspect everything"), CancellationToken::new())
        .await
        .unwrap();

    assert!(prompter.recorded().is_empty(), "read-only tools must not prompt");
    assert!(!outcome.mutated_state);
    assert!(outcome.snapshots.is_empty());

    let reqs = provider.requests();
    assert_eq!(reqs.len(), 2);
    let results = extract_tool_results(&reqs[1]);
    for id in ["c1", "c2", "c3", "c4", "c5"] {
        let (content, is_error) = results.get(id).expect("missing tool result");
        assert!(!is_error, "tool {id} unexpectedly failed: {content}");
        assert!(!content.contains(global_secret), "tool {id} leaked global secret");
        assert!(!content.contains(app_secret), "tool {id} leaked app secret");
        assert!(content.contains(REDACTED_PLACEHOLDER), "tool {id} did not redact secret");
    }
    assert!(!events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, StudioAssistantEvent::ApprovalRequested { .. } | StudioAssistantEvent::StateMutated)));
}

#[tokio::test]
async fn scoped_trust_isolation_blocks_cross_scope_and_high_risk_escalation() {
    let (_tmp_a, target_a, _engine_a) =
        setup_app_sandbox("app_a", "Demo A", AppState::Installed, None);
    // Simulate an already-onboarded app whose existing start command was approved.
    save_approved_start(&target_a.sandbox_dir, &target_a.manifest).unwrap();
    let (_tmp_b, target_b, _engine_b) =
        setup_app_sandbox("app_b", "Demo B", AppState::Draft, None);
    let host = MockHostActions::new(None);
    host.register_sandbox(target_a);
    host.register_sandbox(target_b);

    let driver = FakeSandboxDriver::new();
    let provider = ScriptedProvider::from_responses(vec![
        tool_response(vec![
            // 1. Prompts for sandbox:app_a:write -> TrustSession
            call("w1", "app_write_file", json!({ "app_id": "app_a", "path": "src/one.ts", "content": "1" })),
            // 2. Reuses sandbox:app_a:write -> auto-approved (NO prompt)
            call("w2", "app_write_file", json!({ "app_id": "app_a", "path": "src/two.ts", "content": "2" })),
            // 3. Reuses sandbox:app_a:write for patch_file -> auto-approved (NO prompt)
            call("p1", "app_patch_file", json!({ "app_id": "app_a", "path": "src/two.ts", "old_text": "2", "new_text": "22" })),
            // 4. Non-start-change manifest write reuses sandbox:app_a:write -> auto-approved (NO prompt)
            call("m1", "app_write_manifest", json!({
                "app_id": "app_a",
                "manifest": FictilManifest::sample_web("app_a", "Demo A Renamed")
            })),
            // 5. Yellow command on app_a uses sandbox:app_a:exec -> MUST prompt!
            call("e1", "app_run_command", json!({ "app_id": "app_a", "cmd": "mytool", "args": ["check"] })),
            // 6. Write on app_b uses sandbox:app_b:write -> MUST prompt!
            call("wb1", "app_write_file", json!({ "app_id": "app_b", "path": "src/b.ts", "content": "b" })),
            // 7. Layer 1 import uses host:import -> MUST prompt!
            call("h1", "import_app", json!({ "source_type": "git", "url": "https://example.com/demo.git" })),
            // 8. High-risk Yellow command #1 -> allow_trust_session=false, returns TrustSession
            call("ps1", "app_run_command", json!({ "app_id": "app_a", "cmd": "powershell", "args": ["-Command", "echo 1"] })),
            // 9. High-risk Yellow command #2 -> MUST prompt again!
            call("ps2", "app_run_command", json!({ "app_id": "app_a", "cmd": "powershell", "args": ["-Command", "echo 2"] })),
            // 10. uninstall_app #1 -> allow_trust_session=false, returns TrustSession
            call("u1", "uninstall_app", json!({ "app_id": "app_a" })),
            // 11. uninstall_app #2 -> MUST prompt again!
            call("u2", "uninstall_app", json!({ "app_id": "app_b" })),
            // 12. Red command -> MUST be hard-denied without prompting!
            call("red", "app_run_command", json!({ "app_id": "app_a", "cmd": "reg", "args": ["query", "HKCU\\Software"] })),
        ]),
        text_response("Done testing trust isolation."),
    ]);

    let prompter = RecordingScopedPrompter::uniform(ApprovalDecision::TrustSession);
    let (orch, _events) = build_orchestrator(
        provider.clone(),
        host.clone(),
        prompter.clone(),
        driver.clone(),
        SecretRedactor::default(),
    );

    let outcome = orch
        .run_turn(base_req("Run isolation test"), CancellationToken::new())
        .await
        .unwrap();
    assert!(outcome.mutated_state);

    let recorded = prompter.recorded();
    let scopes: Vec<(&str, &str, bool)> = recorded
        .iter()
        .map(|(scope, req)| (scope.as_str(), req.action_kind.as_str(), req.allow_trust_session))
        .collect();
    assert_eq!(
        scopes,
        vec![
            ("sandbox:app_a:write", "sandbox_write_file", true),
            ("sandbox:app_a:exec", "command_exec", true),
            ("sandbox:app_b:write", "sandbox_write_file", true),
            ("host:import", "host_import", true),
            ("sandbox:app_a:exec", "script_or_shell", false),
            ("sandbox:app_a:exec", "script_or_shell", false),
            ("host:uninstall", "uninstall_app", false),
            ("host:uninstall", "uninstall_app", false),
        ],
        "unexpected approval prompt sequence: {recorded:#?}"
    );

    let results = extract_tool_results(&provider.requests()[1]);
    let (w1_msg, w1_err) = &results["w1"];
    assert!(!w1_err, "{w1_msg}");
    assert!(
        w1_msg.contains("rebuild_app"),
        "editing an Installed app with manifest.build should remind AI to call rebuild_app: {w1_msg}"
    );
    let (red_msg, red_err) = &results["red"];
    assert!(*red_err, "red command must return tool error");
    assert!(
        red_msg.to_lowercase().contains("denied") || red_msg.to_lowercase().contains("forbidden"),
        "unexpected red denial message: {red_msg}"
    );
    assert_eq!(driver.exec_calls().len(), 3, "red command must never reach driver");
    assert_eq!(host.uninstalled.lock().unwrap().as_slice(), &["app_a", "app_b"]);
}

#[tokio::test]
async fn app_write_manifest_updates_approved_start_for_yellow_start_and_rejects_red_start() {
    let (_tmp, target, _engine) =
        setup_app_sandbox("app_a", "Demo A", AppState::Draft, None);
    let sandbox_dir = target.sandbox_dir.clone();
    let host = MockHostActions::new(None);
    host.register_sandbox(target.clone());

    let mut red_manifest = target.manifest.clone();
    red_manifest.start = ManifestCommand {
        cmd: "reg".into(),
        args: vec!["add".into(), "HKCU\\Software\\Bad".into()],
        cwd: None,
        env: BTreeMap::new(),
    };

    let mut yellow_manifest = target.manifest.clone();
    yellow_manifest.start = ManifestCommand {
        cmd: "node".into(),
        args: vec!["-e".into(), "require('./srv')".into()],
        cwd: Some(".".into()),
        env: BTreeMap::new(),
    };

    let mut yellow_manifest_renamed = yellow_manifest.clone();
    yellow_manifest_renamed.name = "Demo A Renamed".into();

    let provider = ScriptedProvider::from_responses(vec![
        tool_response(vec![
            call("r1", "app_write_manifest", json!({ "app_id": "app_a", "manifest": red_manifest })),
            call("y1", "app_write_manifest", json!({ "app_id": "app_a", "manifest": yellow_manifest })),
            call("y2", "app_write_manifest", json!({ "app_id": "app_a", "manifest": yellow_manifest_renamed })),
        ]),
        text_response("Updated manifest."),
    ]);
    let prompter = RecordingScopedPrompter::uniform(ApprovalDecision::AllowOnce);
    let (orch, events) = build_orchestrator(
        provider.clone(),
        host,
        prompter.clone(),
        FakeSandboxDriver::new(),
        SecretRedactor::default(),
    );

    let outcome = orch
        .run_turn(base_req("Change start command"), CancellationToken::new())
        .await
        .unwrap();
    assert!(outcome.mutated_state);

    let results = extract_tool_results(&provider.requests()[1]);
    assert!(results["r1"].1, "red start manifest must fail");
    assert!(!results["y1"].1, "yellow start manifest should succeed after AllowOnce: {}", results["y1"].0);
    assert!(!results["y2"].1, "re-saving approved start command should succeed: {}", results["y2"].0);

    let recorded = prompter.recorded();
    assert_eq!(recorded.len(), 2, "red start must not prompt, yellow start prompts manifest_start_change, repeat edit prompts write");
    assert_eq!(recorded[0].0, "sandbox:app_a:manifest_start");
    assert_eq!(recorded[0].1.action_kind, "manifest_start_change");
    assert!(!recorded[0].1.allow_trust_session);
    assert!(recorded[0].1.raw_command.contains("node"));
    assert_eq!(recorded[1].0, "sandbox:app_a:write");
    assert_eq!(recorded[1].1.action_kind, "sandbox_write_manifest");
    assert!(recorded[1].1.allow_trust_session);

    let saved = load_approved_start(&sandbox_dir).expect("approved_start.json must be written");
    assert_eq!(saved.cmd, "node");
    assert_eq!(saved.args, vec!["-e", "require('./srv')"]);
    assert!(matches_approved_start(&sandbox_dir, &yellow_manifest));
    assert!(events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, StudioAssistantEvent::StateMutated)));
}

#[tokio::test]
async fn sandbox_write_tools_return_error_when_app_running_or_busy() {
    let (_tmp, target, _engine) =
        setup_app_sandbox("app_a", "Demo A", AppState::Installed, None);
    let host = MockHostActions::new(None);
    host.register_sandbox(target);
    host.set_busy("app_a", "app is currently running");

    let provider = ScriptedProvider::from_responses(vec![
        tool_response(vec![
            call("w1", "app_write_file", json!({ "app_id": "app_a", "path": "src/new.ts", "content": "x" })),
            call("e1", "app_run_command", json!({ "app_id": "app_a", "cmd": "node", "args": ["--version"] })),
            call("r1", "app_read_file", json!({ "app_id": "app_a", "path": "src/index.ts" })),
        ]),
        text_response("The app is running; please stop it first."),
    ]);
    let prompter = RecordingScopedPrompter::uniform(ApprovalDecision::AllowOnce);
    let (orch, _events) = build_orchestrator(
        provider.clone(),
        host,
        prompter.clone(),
        FakeSandboxDriver::new(),
        SecretRedactor::default(),
    );

    let outcome = orch
        .run_turn(base_req("Fix while running"), CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(outcome.assistant_text, "The app is running; please stop it first.");
    assert!(!outcome.mutated_state);
    assert!(outcome.snapshots.is_empty());
    assert!(prompter.recorded().is_empty(), "busy check must fail before prompting");

    let results = extract_tool_results(&provider.requests()[1]);
    assert!(results["w1"].1, "app_write_file must return tool error when busy");
    assert!(results["w1"].0.contains("running"));
    assert!(results["e1"].1, "app_run_command must return tool error when busy");
    assert!(results["e1"].0.contains("running"));
    assert!(!results["r1"].1, "read-only app_read_file should still succeed while running");
}

#[tokio::test]
async fn host_action_tools_emit_state_mutation_and_started_job_and_git_snapshot() {
    let (_tmp, target, engine) =
        setup_app_sandbox("app_a", "Demo A", AppState::Draft, None);
    assert_eq!(engine.list_snapshots().unwrap().len(), 1);
    let host = MockHostActions::new(None);
    host.register_sandbox(target);

    let provider = ScriptedProvider::from_responses(vec![
        tool_response(vec![
            call("imp", "import_app", json!({ "source_type": "recipe", "recipe_id": "demo-recipe", "name": "Demo" })),
            call("net_bad", "update_network_settings", json!({ "mirror_preset": "invalid_preset" })),
            call("net_ok", "update_network_settings", json!({ "mirror_preset": "china", "inherit_system_proxy": false })),
            call("wf", "app_write_file", json!({ "app_id": "app_a", "path": "src/fixed.ts", "content": "export const ok = true;\n" })),
        ]),
        text_response("Imported, updated settings, and saved fix."),
    ]);
    let prompter = RecordingScopedPrompter::uniform(ApprovalDecision::AllowOnce);
    let (orch, events) = build_orchestrator(
        provider.clone(),
        host.clone(),
        prompter,
        FakeSandboxDriver::new(),
        SecretRedactor::default(),
    );

    let outcome = orch
        .run_turn(base_req("Import, set mirror, and patch app_a"), CancellationToken::new())
        .await
        .unwrap();

    assert!(outcome.mutated_state);
    assert_eq!(outcome.started_jobs.len(), 1);
    assert_eq!(outcome.started_jobs[0].app_id, "imported_app");
    assert_eq!(outcome.started_jobs[0].job_id, "job-001");
    assert_eq!(outcome.snapshots.len(), 1);
    assert_eq!(outcome.snapshots[0].app_id, "app_a");
    assert_eq!(engine.list_snapshots().unwrap().len(), 2);

    assert!(outcome.affected_apps.contains(&"imported_app".to_string()));
    assert!(outcome.affected_apps.contains(&"app_a".to_string()));

    let results = extract_tool_results(&provider.requests()[1]);
    assert!(!results["imp"].1, "{}", results["imp"].0);
    assert!(results["net_bad"].1, "invalid mirror preset must return tool error");
    assert!(!results["net_ok"].1, "{}", results["net_ok"].0);
    assert!(!results["wf"].1, "{}", results["wf"].0);
    assert_eq!(host.network_updates.lock().unwrap().len(), 1);

    let recorded_events = events.lock().unwrap();
    assert!(recorded_events.iter().any(|e| matches!(e, StudioAssistantEvent::StateMutated)));
    assert!(recorded_events.iter().any(|e| matches!(e, StudioAssistantEvent::StartedJob { .. })));
    assert!(recorded_events
        .iter()
        .any(|e| matches!(e, StudioAssistantEvent::SnapshotCommitted { app_id, .. } if app_id == "app_a")));
}

struct HookedScopedPrompter {
    on_request: Arc<dyn Fn(&str, &ApprovalRequest) + Send + Sync>,
    decision: ApprovalDecision,
    recorded: Mutex<Vec<(String, ApprovalRequest)>>,
}

#[async_trait]
impl StudioScopedApprovalPrompter for HookedScopedPrompter {
    async fn request_scoped_approval(
        &self,
        scope_key: &str,
        req: ApprovalRequest,
    ) -> Result<ApprovalDecision, AgentError> {
        self.recorded
            .lock()
            .unwrap()
            .push((scope_key.to_string(), req.clone()));
        (self.on_request)(scope_key, &req);
        Ok(self.decision)
    }
}

#[tokio::test]
async fn mid_turn_provider_error_and_cancellation_commit_snapshots_for_written_files() {
    // Sub-case A: provider error on step 2 after step 1 wrote a file.
    let (_tmp_err, target_err, engine_err) =
        setup_app_sandbox("app_a", "Demo A", AppState::Draft, None);
    let host_err = MockHostActions::new(None);
    host_err.register_sandbox(target_err);
    let provider_err = ScriptedProvider::from_steps(vec![
        Box::new(|_req, _sink, _cancel| {
            Ok(tool_response(vec![call(
                "w1",
                "app_write_file",
                json!({ "app_id": "app_a", "path": "src/partial.ts", "content": "export const p = 1;\n" }),
            )]))
        }),
        Box::new(|_req, _sink, _cancel| Err(AgentError::Transport("provider boom".into()))),
    ]);
    let (orch_err, events_err) = build_orchestrator(
        provider_err,
        host_err,
        RecordingScopedPrompter::uniform(ApprovalDecision::AllowOnce),
        FakeSandboxDriver::new(),
        SecretRedactor::default(),
    );
    let err = orch_err
        .run_turn(base_req("Write then fail"), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Transport(_)), "unexpected err: {err:?}");
    assert_eq!(
        engine_err.list_snapshots().unwrap().len(),
        2,
        "snapshot must commit for already-written files on mid-turn provider error"
    );
    {
        let evs = events_err.lock().unwrap();
        let snap_pos = evs
            .iter()
            .position(|e| matches!(e, StudioAssistantEvent::SnapshotCommitted { app_id, .. } if app_id == "app_a"))
            .expect("missing SnapshotCommitted before TurnFailed");
        let fail_pos = evs
            .iter()
            .position(|e| matches!(e, StudioAssistantEvent::TurnFailed { .. }))
            .expect("missing TurnFailed");
        assert!(snap_pos < fail_pos);
    }

    // Sub-case B: cancellation on step 2 after step 1 wrote a file.
    let (_tmp_cancel, target_cancel, engine_cancel) =
        setup_app_sandbox("app_a", "Demo A", AppState::Draft, None);
    let host_cancel = MockHostActions::new(None);
    host_cancel.register_sandbox(target_cancel);
    let provider_cancel = ScriptedProvider::from_steps(vec![
        Box::new(|_req, _sink, _cancel| {
            Ok(tool_response(vec![call(
                "w1",
                "app_write_file",
                json!({ "app_id": "app_a", "path": "src/partial.ts", "content": "export const p = 2;\n" }),
            )]))
        }),
        Box::new(|_req, _sink, cancel| {
            cancel.cancel();
            Err(AgentError::Cancelled)
        }),
    ]);
    let (orch_cancel, events_cancel) = build_orchestrator(
        provider_cancel,
        host_cancel,
        RecordingScopedPrompter::uniform(ApprovalDecision::AllowOnce),
        FakeSandboxDriver::new(),
        SecretRedactor::default(),
    );
    let cancel_err = orch_cancel
        .run_turn(base_req("Write then cancel"), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(cancel_err, AgentError::Cancelled));
    assert_eq!(
        engine_cancel.list_snapshots().unwrap().len(),
        2,
        "snapshot must commit for already-written files on mid-turn cancellation"
    );
    {
        let evs = events_cancel.lock().unwrap();
        let snap_pos = evs
            .iter()
            .position(|e| matches!(e, StudioAssistantEvent::SnapshotCommitted { app_id, .. } if app_id == "app_a"))
            .expect("missing SnapshotCommitted before TurnCancelled");
        let cancel_pos = evs
            .iter()
            .position(|e| matches!(e, StudioAssistantEvent::TurnCancelled))
            .expect("missing TurnCancelled");
        assert!(snap_pos < cancel_pos);
    }
}

#[tokio::test]
async fn post_approval_busy_recheck_blocks_write_patch_and_manifest() {
    let mut renamed_manifest = FictilManifest::sample_web("app_a", "Should Not Write");
    renamed_manifest.name = "Should Not Write".into();

    let cases = [
        call(
            "op",
            "app_write_file",
            json!({ "app_id": "app_a", "path": "src/new.ts", "content": "nope" }),
        ),
        call(
            "op",
            "app_patch_file",
            json!({ "app_id": "app_a", "path": "src/index.ts", "old_text": "hello", "new_text": "bye" }),
        ),
        call(
            "op",
            "app_write_manifest",
            json!({ "app_id": "app_a", "manifest": renamed_manifest }),
        ),
    ];

    for tool_call in cases {
        let tool_name = tool_call.name.clone();
        let (_tmp, target, engine) =
            setup_app_sandbox("app_a", "Demo A", AppState::Draft, None);
        let ws = target.sandbox_dir.join("workspace");
        let manifest_path = target.sandbox_dir.join("fictil.manifest.json");
        let orig_index = fs::read_to_string(ws.join("src/index.ts")).unwrap();
        let orig_manifest = fs::read_to_string(&manifest_path).unwrap();
        let host = MockHostActions::new(None);
        host.register_sandbox(target);

        let host_hook = Arc::clone(&host);
        let prompter = Arc::new(HookedScopedPrompter {
            on_request: Arc::new(move |_scope, _req| {
                host_hook.set_busy("app_a", "launched during approval");
            }),
            decision: ApprovalDecision::AllowOnce,
            recorded: Mutex::new(Vec::new()),
        });

        let provider = ScriptedProvider::from_responses(vec![
            tool_response(vec![tool_call]),
            text_response("Stopped because app became busy."),
        ]);

        let (orch, events) = build_orchestrator(
            provider.clone(),
            host,
            prompter.clone(),
            FakeSandboxDriver::new(),
            SecretRedactor::default(),
        );
        let outcome = orch
            .run_turn(base_req("Modify while user launches app"), CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(
            prompter.recorded.lock().unwrap().len(),
            1,
            "{tool_name} must reach approval prompt and fail on post-approval recheck"
        );
        assert!(!outcome.mutated_state, "{tool_name} must not mutate state");
        assert!(outcome.snapshots.is_empty(), "{tool_name} must not commit snapshot");
        assert_eq!(engine.list_snapshots().unwrap().len(), 1);
        assert!(!ws.join("src/new.ts").exists());
        assert_eq!(fs::read_to_string(ws.join("src/index.ts")).unwrap(), orig_index);
        assert_eq!(fs::read_to_string(&manifest_path).unwrap(), orig_manifest);
        assert!(!events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, StudioAssistantEvent::StateMutated)));

        let results = extract_tool_results(&provider.requests()[1]);
        assert!(
            results["op"].1 && results["op"].0.contains("launched during approval"),
            "{tool_name} unexpected result: {:?}",
            results["op"]
        );
    }
}

#[tokio::test]
async fn post_approval_busy_recheck_blocks_run_command() {
    let (_tmp, target, engine) = setup_app_sandbox("app_a", "Demo A", AppState::Draft, None);
    let host = MockHostActions::new(None);
    host.register_sandbox(target);

    let host_hook = Arc::clone(&host);
    let prompter = Arc::new(HookedScopedPrompter {
        on_request: Arc::new(move |_scope, _req| {
            host_hook.set_busy("app_a", "launched during approval");
        }),
        decision: ApprovalDecision::AllowOnce,
        recorded: Mutex::new(Vec::new()),
    });

    let driver = FakeSandboxDriver::new();
    let provider = ScriptedProvider::from_responses(vec![
        tool_response(vec![call(
            "cmd1",
            "app_run_command",
            json!({ "app_id": "app_a", "cmd": "mytool", "args": ["check"] }),
        )]),
        text_response("Stopped because app became busy."),
    ]);

    let (orch, events) = build_orchestrator(
        provider.clone(),
        host,
        prompter.clone(),
        driver.clone(),
        SecretRedactor::default(),
    );
    let outcome = orch
        .run_turn(
            base_req("Run command while user launches app"),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(
        prompter.recorded.lock().unwrap().len(),
        1,
        "app_run_command must reach approval prompt and fail on post-approval recheck"
    );
    assert!(
        driver.exec_calls().is_empty(),
        "app_run_command must not spawn when app became busy during approval"
    );
    assert!(!outcome.mutated_state);
    assert!(outcome.snapshots.is_empty());
    assert_eq!(engine.list_snapshots().unwrap().len(), 1);
    assert!(!events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, StudioAssistantEvent::StateMutated)));

    let results = extract_tool_results(&provider.requests()[1]);
    assert!(
        results["cmd1"].1 && results["cmd1"].0.contains("launched during approval"),
        "unexpected app_run_command result: {:?}",
        results["cmd1"]
    );
}

#[tokio::test]
async fn same_turn_edit_then_uninstall_skips_snapshot_and_avoids_zombie_dir() {
    let (_tmp, target, _engine) = setup_app_sandbox("app_a", "Demo A", AppState::Draft, None);
    let sandbox_dir = target.sandbox_dir.clone();
    let host = MockHostActions::new(None);
    host.register_sandbox(target);
    host.set_delete_sandbox_on_uninstall(true);

    let provider = ScriptedProvider::from_responses(vec![
        tool_response(vec![
            call(
                "w1",
                "app_write_file",
                json!({ "app_id": "app_a", "path": "src/temp.ts", "content": "export const tmp = 1;\n" }),
            ),
            call("u1", "uninstall_app", json!({ "app_id": "app_a" })),
        ]),
        text_response("Edited then uninstalled app_a."),
    ]);

    let (orch, events) = build_orchestrator(
        provider.clone(),
        host.clone(),
        RecordingScopedPrompter::uniform(ApprovalDecision::AllowOnce),
        FakeSandboxDriver::new(),
        SecretRedactor::default(),
    );
    let outcome = orch
        .run_turn(
            base_req("Edit then uninstall app_a"),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let results = extract_tool_results(&provider.requests()[1]);
    assert!(!results["w1"].1, "app_write_file failed: {}", results["w1"].0);
    assert!(!results["u1"].1, "uninstall_app failed: {}", results["u1"].0);
    assert!(outcome.mutated_state);
    assert!(
        outcome.snapshots.is_empty(),
        "uninstalled app must not be snapshotted at turn end"
    );
    assert_eq!(host.uninstalled.lock().unwrap().as_slice(), &["app_a"]);
    assert!(
        !sandbox_dir.exists(),
        "sandbox directory must not be recreated after uninstall_app: {}",
        sandbox_dir.display()
    );
    assert!(
        !events.lock().unwrap().iter().any(|e| matches!(
            e,
            StudioAssistantEvent::SnapshotCommitted { app_id, .. } if app_id == "app_a"
        )),
        "must not emit SnapshotCommitted for uninstalled app"
    );
}

#[tokio::test]
async fn write_manifest_emits_state_mutated_even_if_save_approved_start_fails() {
    let (_tmp, target, engine) =
        setup_app_sandbox("app_a", "Demo A", AppState::Draft, None);
    let sandbox_dir = target.sandbox_dir.clone();
    // Place a directory at .fictil/approved_start.json so save_approved_start fails after write_manifest writes.
    fs::create_dir_all(sandbox_dir.join(".fictil/approved_start.json")).unwrap();

    let host = MockHostActions::new(None);
    host.register_sandbox(target.clone());

    let mut yellow_manifest = target.manifest.clone();
    yellow_manifest.start = ManifestCommand {
        cmd: "node".into(),
        args: vec!["-e".into(), "require('./srv')".into()],
        cwd: Some(".".into()),
        env: BTreeMap::new(),
    };

    let provider = ScriptedProvider::from_responses(vec![
        tool_response(vec![call(
            "m1",
            "app_write_manifest",
            json!({ "app_id": "app_a", "manifest": yellow_manifest }),
        )]),
        text_response("Manifest wrote, approved_start failed."),
    ]);

    let (orch, events) = build_orchestrator(
        provider.clone(),
        host,
        RecordingScopedPrompter::uniform(ApprovalDecision::AllowOnce),
        FakeSandboxDriver::new(),
        SecretRedactor::default(),
    );
    let outcome = orch
        .run_turn(base_req("Update yellow start"), CancellationToken::new())
        .await
        .unwrap();

    let results = extract_tool_results(&provider.requests()[1]);
    assert!(
        results["m1"].1,
        "expected tool error when save_approved_start fails: {}",
        results["m1"].0
    );
    assert!(outcome.mutated_state, "mutated_state must be true after manifest write");
    assert!(outcome.affected_apps.contains(&"app_a".to_string()));
    assert_eq!(outcome.snapshots.len(), 1);
    assert_eq!(engine.list_snapshots().unwrap().len(), 2);
    assert!(events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, StudioAssistantEvent::StateMutated)));
}
