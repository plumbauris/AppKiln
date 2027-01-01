use async_trait::async_trait;
use fictil_agent::{
    wait_for_visible_window, AgentError, ApprovalDecision, ApprovalPrompter, ApprovalRequest,
    ByokProxyProvisioner, ChatMessage, CompatibilityVerdict, ContentPart, ImportSource,
    LlmProvider, LlmRequest, LlmResponse, OnboardingConfig, OnboardingDeps, OnboardingEvent,
    OnboardingOrchestrator, OnboardingPhase, SecretPrompter, SecretSubmission, StreamSink,
    TokenUsage, ToolCall,
};
use fictil_core::{
    AiProviderKind, AppKind, FictilManifest, FictilRoot, ManifestCommand, ReadinessSpec, RuntimeSpec,
    SecretRequirement, SecretStore, Settings, SourceMeta, WindowSpec,
};
use fictil_sandbox::{is_pid_alive, SandboxDriver, WinUserlandSandbox};
use fictil_snapshot::SnapshotEngine;
use serde_json::json;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

struct DenyApprovalPrompter;

#[async_trait]
impl ApprovalPrompter for DenyApprovalPrompter {
    async fn request_approval(&self, _req: ApprovalRequest) -> Result<ApprovalDecision, AgentError> {
        Ok(ApprovalDecision::Deny)
    }
}

struct RecordingApprovalPrompter {
    decision: ApprovalDecision,
    requests: Mutex<Vec<ApprovalRequest>>,
}

impl RecordingApprovalPrompter {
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
impl ApprovalPrompter for RecordingApprovalPrompter {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError> {
        self.requests.lock().unwrap().push(req);
        Ok(self.decision)
    }
}

#[derive(Debug)]
struct ScriptedLlmProvider {
    calls: AtomicUsize,
    recorded_requests: Mutex<Vec<LlmRequest>>,
    script: Mutex<VecDeque<LlmResponse>>,
}

impl ScriptedLlmProvider {
    fn new(responses: Vec<LlmResponse>) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            recorded_requests: Mutex::new(Vec::new()),
            script: Mutex::new(responses.into()),
        })
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::Acquire)
    }

    fn requests(&self) -> Vec<LlmRequest> {
        self.recorded_requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedLlmProvider {
    fn provider_kind(&self) -> AiProviderKind {
        AiProviderKind::OpenAiCompatible
    }

    async fn stream_chat(
        &self,
        req: LlmRequest,
        _sink: StreamSink,
        cancel: CancellationToken,
    ) -> Result<LlmResponse, AgentError> {
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        self.calls.fetch_add(1, Ordering::AcqRel);
        self.recorded_requests.lock().unwrap().push(req);
        let resp = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| LlmResponse {
                text: "done".into(),
                tool_calls: vec![],
                usage: TokenUsage::default(),
                stop_reason: Some("end_turn".into()),
                replay_parts: Vec::new(),
            });
        Ok(resp)
    }
}

struct MockSecretPrompter {
    calls: AtomicUsize,
    requested: Mutex<Vec<Vec<SecretRequirement>>>,
    submission: SecretSubmission,
}

impl MockSecretPrompter {
    fn new(submission: SecretSubmission) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            requested: Mutex::new(Vec::new()),
            submission,
        })
    }
}

#[async_trait]
impl SecretPrompter for MockSecretPrompter {
    async fn request_secrets(
        &self,
        _app_id: &str,
        reqs: Vec<SecretRequirement>,
    ) -> Result<SecretSubmission, AgentError> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        self.requested.lock().unwrap().push(reqs);
        Ok(self.submission.clone())
    }
}

struct MockByokProvisioner {
    calls: AtomicUsize,
    env: HashMap<String, String>,
}

impl MockByokProvisioner {
    fn new(env: HashMap<String, String>) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            env,
        })
    }
}

#[async_trait]
impl ByokProxyProvisioner for MockByokProvisioner {
    async fn provision_byok(&self, _app_id: &str) -> Result<HashMap<String, String>, AgentError> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        Ok(self.env.clone())
    }
}

fn find_real_python() -> PathBuf {
    let output = Command::new("where.exe")
        .arg("python")
        .output()
        .expect("where.exe python should run");
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("windowsapps") {
            continue;
        }
        let p = PathBuf::from(trimmed);
        if p.is_file() {
            return p;
        }
    }
    panic!("no real python executable found on PATH (excluding WindowsApps): {text}");
}

fn find_real_git() -> PathBuf {
    let output = Command::new("where.exe")
        .arg("git")
        .output()
        .expect("where.exe git should run");
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return p;
            }
        }
    }
    panic!("no git executable found on PATH: {text}");
}

fn make_temp_root() -> (tempfile::TempDir, FictilRoot) {
    let tmp = tempfile::tempdir().expect("create tempdir");
    let root = FictilRoot::new(tmp.path().join("Fictil")).expect("valid FictilRoot");
    root.ensure_layout().expect("create FictilRoot layout");
    (tmp, root)
}

fn make_manifest(id: &str, name: &str, cmd: &Path, args: Vec<String>, timeout_sec: u32) -> FictilManifest {
    FictilManifest {
        schema: "https://fictil.dev/schemas/manifest-v1.json".into(),
        schema_version: 1,
        id: id.into(),
        name: name.into(),
        kind: AppKind::Web,
        app_mode: Default::default(),
        runtimes: RuntimeSpec::default(),
        required_secrets: vec![],
        setup: vec![],
        start: ManifestCommand {
            cmd: cmd.to_string_lossy().into_owned(),
            args,
            cwd: Some(".".into()),
            env: BTreeMap::new(),
        },
        build: None,
        services: vec![],
        routes: vec![],
        readiness: ReadinessSpec::Http {
            url: "http://127.0.0.1:{{PORT}}/".into(),
            timeout_sec,
        },
        window: WindowSpec {
            width: 800,
            height: 600,
            title: name.into(),
        },
        widget: None,
        declared_permissions: None,
        triggers: vec![],
        shutdown: None,
        userdata_paths: vec!["data".into()],
        source: SourceMeta {
            source_type: "local".into(),
            url: None,
            imported_at: "2026-12-30T00:00:00Z".into(),
        },
    }
}

fn event_recorder() -> (Arc<Mutex<Vec<OnboardingEvent>>>, fictil_agent::OnboardingEventSink) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink_events = Arc::clone(&events);
    let sink = Arc::new(move |ev: OnboardingEvent| {
        sink_events.lock().unwrap().push(ev);
    });
    (events, sink)
}

async fn http_get_body(origin: &str) -> String {
    let rest = origin.strip_prefix("http://").expect("http origin");
    let (host, port_str) = rest.split_once(':').expect("host:port");
    let port: u16 = port_str.parse().expect("port");
    let mut stream = TcpStream::connect((host, port)).await.expect("connect");
    let req = format!("GET / HTTP/1.1\r\nHost: {rest}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.expect("write req");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read resp");
    String::from_utf8_lossy(&buf).into_owned()
}

fn flatten_messages_text(messages: &[ChatMessage]) -> String {
    let mut out = String::new();
    for msg in messages {
        for part in &msg.parts {
            match part {
                ContentPart::Text(t)
                | ContentPart::OpenAiReasoningContent(t)
                | ContentPart::GeminiSignedText { text: t, .. } => {
                    out.push_str(t);
                    out.push('\n');
                }
                ContentPart::AnthropicThinking { thinking, .. } => {
                    out.push_str(thinking);
                    out.push('\n');
                }
                ContentPart::AnthropicRedactedThinking { data } => {
                    out.push_str(data);
                    out.push('\n');
                }
                ContentPart::GeminiThought { text, .. } => {
                    if let Some(t) = text {
                        out.push_str(t);
                        out.push('\n');
                    }
                }
                ContentPart::ToolCall(tc) | ContentPart::GeminiSignedToolCall { call: tc, .. } => {
                    out.push_str(&tc.name);
                    out.push(' ');
                    out.push_str(&tc.arguments.to_string());
                    out.push('\n');
                }
                ContentPart::ToolResult(tr) => {
                    out.push_str(&tr.content);
                    out.push('\n');
                }
                ContentPart::ImagePngBase64 { .. } => {}
            }
        }
    }
    out
}

#[tokio::test]
async fn unsupported_maven_repo_terminates_without_llm_calls() {
    let (_tmp, root) = make_temp_root();
    let src = tempfile::tempdir().unwrap();
    fs::write(
        src.path().join("pom.xml"),
        "<project><modelVersion>4.0.0</modelVersion><artifactId>pure-java</artifactId></project>\n",
    )
    .unwrap();
    fs::create_dir_all(src.path().join("src")).unwrap();
    fs::write(src.path().join("src/Main.java"), "class Main {}\n").unwrap();

    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));
    let provider = ScriptedLlmProvider::new(vec![]);
    let (events, sink) = event_recorder();

    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root,
        settings: Settings::default(),
        driver,
        git_exe: find_real_git(),
        provider: Some(provider.clone()),
        approval_prompter: Arc::new(DenyApprovalPrompter),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig::default(),
        event_sink: Some(sink),
    });

    let err = orchestrator
        .run(
            &ImportSource::LocalDir {
                path: src.path().to_path_buf(),
            },
            Some("PureRust"),
            CancellationToken::new(),
        )
        .await
        .expect_err("pure Rust repo must be unsupported");

    assert!(
        matches!(err, AgentError::Unsupported { .. }),
        "expected Unsupported error, got {err:?}"
    );
    assert_eq!(provider.call_count(), 0, "LLM must never be called for unsupported repos");

    let recorded = events.lock().unwrap();
    assert!(recorded.iter().any(|ev| matches!(
        ev,
        OnboardingEvent::CompatibilityVerdict { report }
            if matches!(report.verdict, CompatibilityVerdict::Unsupported { .. })
    )));
    assert!(recorded.iter().any(|ev| matches!(
        ev,
        OnboardingEvent::PhaseChanged {
            phase: OnboardingPhase::Unsupported
        }
    )));
}

#[tokio::test]
async fn fast_path_python_http_server_boots_snapshots_and_terminates_without_ai() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("index.html"), "<h1>Fictil Fast Path OK</h1>").unwrap();
    let manifest = make_manifest(
        "fixture1",
        "FastPathHttp",
        &python_exe,
        vec![
            "-m".into(),
            "http.server".into(),
            "{{PORT}}".into(),
            "--bind".into(),
            "127.0.0.1".into(),
        ],
        15,
    );
    manifest.save(&src.path().join("fictil.manifest.json")).unwrap();

    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));
    let approval = RecordingApprovalPrompter::new(ApprovalDecision::Deny);
    let (events, sink) = event_recorder();
    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root: root.clone(),
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe: git_exe.clone(),
        provider: None,
        approval_prompter: approval.clone(),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: Some(sink),
    });

    let outcome = orchestrator
        .run(
            &ImportSource::LocalDir {
                path: src.path().to_path_buf(),
            },
            Some("FastPathHttp"),
            CancellationToken::new(),
        )
        .await
        .expect("fast path should succeed without AI provider");

    assert!(
        approval.requests().is_empty(),
        "standard safe fast-path manifest must not prompt for approval: {:?}",
        approval.requests()
    );

    assert_eq!(outcome.repair_rounds_used, 0);
    let origin = outcome.origin.as_deref().expect("web app should return origin");
    assert!(origin.starts_with("http://127.0.0.1:"));
    let resp = http_get_body(origin).await;
    assert!(resp.contains("200 OK"), "unexpected HTTP response: {resp}");
    assert!(resp.contains("Fictil Fast Path OK"), "body mismatch: {resp}");

    let sandbox_dir = root.try_sandbox_dir(&outcome.app_id).unwrap();
    let snapshots = SnapshotEngine::new(sandbox_dir, git_exe)
        .list_snapshots()
        .expect("list snapshots");
    let summaries: Vec<&str> = snapshots.iter().map(|s| s.summary.as_str()).collect();
    assert!(
        summaries.contains(&"Imported source"),
        "missing Imported source snapshot: {summaries:?}"
    );
    assert!(
        summaries.contains(&"Initial working setup"),
        "missing Initial working setup snapshot: {summaries:?}"
    );

    driver
        .terminate_tree(&outcome.running_handle.id)
        .await
        .expect("terminate sandbox tree");
    assert!(driver.list_pids(&outcome.running_handle.id).await.is_err());

    let recorded = events.lock().unwrap();
    assert!(recorded.iter().any(|ev| matches!(
        ev,
        OnboardingEvent::PhaseChanged {
            phase: OnboardingPhase::Ready
        }
    )));
    assert!(recorded.iter().any(|ev| matches!(
        ev,
        OnboardingEvent::Completed { repair_rounds_used: 0, .. }
    )));
}

#[tokio::test]
async fn self_healing_loop_patches_broken_python_server_with_120_line_capped_log_and_commits() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let src = tempfile::tempdir().unwrap();

    // Emits > 130 lines to stderr before crashing so the test proves tail truncation <= 120 lines.
    let broken_server = r#"import sys
for i in range(1, 141):
    print(f"LOG_LINE_{i:03d}", file=sys.stderr, flush=True)
raise RuntimeError("BROKEN_SERVER_BOOM")
"#;
    fs::write(src.path().join("server.py"), broken_server).unwrap();
    let manifest = make_manifest(
        "broken01",
        "SelfHealApp",
        &python_exe,
        vec!["server.py".into(), "{{PORT}}".into()],
        10,
    );
    manifest.save(&src.path().join("fictil.manifest.json")).unwrap();

    let fixed_server = r#"import sys
from http.server import BaseHTTPRequestHandler, HTTPServer

port = int(sys.argv[1])

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"Fictil Healed OK"
        self.send_response(200)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, fmt, *args):
        pass

HTTPServer(("127.0.0.1", port), Handler).serve_forever()
"#;

    let provider = ScriptedLlmProvider::new(vec![
        LlmResponse {
            text: "Patching server.py to bind 127.0.0.1 on the assigned port.".into(),
            tool_calls: vec![ToolCall {
                id: "call_patch_1".into(),
                name: "patch_file".into(),
                arguments: json!({
                    "path": "server.py",
                    "find": broken_server,
                    "replace": fixed_server,
                }),
            }],
            usage: TokenUsage::default(),
            stop_reason: Some("tool_use".into()),
            replay_parts: Vec::new(),
        },
        LlmResponse {
            text: "Patched server.py; ready to relaunch.".into(),
            tool_calls: vec![],
            usage: TokenUsage::default(),
            stop_reason: Some("end_turn".into()),
            replay_parts: Vec::new(),
        },
    ]);

    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));
    let (events, sink) = event_recorder();
    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root: root.clone(),
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe: git_exe.clone(),
        provider: Some(provider.clone()),
        approval_prompter: RecordingApprovalPrompter::new(ApprovalDecision::TrustSession),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: Some(sink),
    });

    let outcome = orchestrator
        .run(
            &ImportSource::LocalDir {
                path: src.path().to_path_buf(),
            },
            Some("SelfHealApp"),
            CancellationToken::new(),
        )
        .await
        .expect("self-healing should succeed on round 1 repair");

    assert_eq!(outcome.repair_rounds_used, 1);
    let origin = outcome.origin.as_deref().expect("origin");
    let resp = http_get_body(origin).await;
    assert!(resp.contains("200 OK"), "unexpected response: {resp}");
    assert!(resp.contains("Fictil Healed OK"), "unexpected body: {resp}");

    // Verify LLM saw the tail of stderr capped at <= 120 lines (early lines dropped).
    let reqs = provider.requests();
    assert!(!reqs.is_empty());
    let first_prompt_text = flatten_messages_text(&reqs[0].messages);
    assert!(first_prompt_text.contains("BROKEN_SERVER_BOOM"));
    assert!(first_prompt_text.contains("LOG_LINE_140"));
    assert!(
        !first_prompt_text.contains("LOG_LINE_001"),
        "expected early log lines past 120-line tail cap to be trimmed"
    );
    let log_line_mentions = first_prompt_text.matches("LOG_LINE_").count();
    assert!(
        log_line_mentions <= 120,
        "expected <= 120 LOG_LINE_ entries in LLM prompt, got {log_line_mentions}"
    );

    let recorded = events.lock().unwrap();
    assert!(recorded.iter().any(|ev| matches!(
        ev,
        OnboardingEvent::PhaseChanged {
            phase: OnboardingPhase::SelfHealing {
                round: 1,
                max_rounds: 5
            }
        }
    )));

    let sandbox_dir = root.try_sandbox_dir(&outcome.app_id).unwrap();
    let snapshots = SnapshotEngine::new(sandbox_dir, git_exe)
        .list_snapshots()
        .unwrap();
    let summaries: Vec<&str> = snapshots.iter().map(|s| s.summary.as_str()).collect();
    assert!(summaries.contains(&"Imported source"));
    assert!(summaries.contains(&"Initial working setup"));

    driver
        .terminate_tree(&outcome.running_handle.id)
        .await
        .unwrap();
}

#[tokio::test]
async fn secret_gate_and_byok_provisioner_store_dpapi_inject_env_and_redact_everywhere() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let src = tempfile::tempdir().unwrap();

    let user_secret = "sk-test-ultra-secret-987654321";
    let byok_token = "fictil-tok-ephemeral-xyz987654";
    let byok_url = "http://127.0.0.1:45555/v1";

    fs::write(src.path().join(".env.example"), "OPENAI_API_KEY=\n").unwrap();
    let server_v1 = format!(
        r#"import os, sys
print("LEAK_CHECK_USER=" + os.environ.get("OPENAI_API_KEY", ""), file=sys.stderr, flush=True)
print("LEAK_CHECK_BYOK=" + os.environ.get("BYOK_PROXY_TOKEN", ""), file=sys.stderr, flush=True)
raise RuntimeError("FIRST_RUN_NEEDS_PATCH " + os.environ.get("OPENAI_API_KEY", ""))
"#
    );
    fs::write(src.path().join("server.py"), &server_v1).unwrap();
    let manifest = make_manifest(
        "secret01",
        "SecretGateApp",
        &python_exe,
        vec!["server.py".into(), "{{PORT}}".into()],
        10,
    );
    manifest.save(&src.path().join("fictil.manifest.json")).unwrap();

    let server_v2 = format!(
        r#"import hashlib, os, sys
from http.server import BaseHTTPRequestHandler, HTTPServer

port = int(sys.argv[1])
key = os.environ.get("OPENAI_API_KEY", "")
byok = os.environ.get("BYOK_PROXY_TOKEN", "")
base = os.environ.get("OPENAI_BASE_URL", "")
ok = (
    hashlib.sha256(key.encode()).hexdigest().startswith("{key_hash_prefix}")
    and hashlib.sha256(byok.encode()).hexdigest().startswith("{byok_hash_prefix}")
    and base == "{byok_url}"
)

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"SECRETS_VERIFIED_OK" if ok else b"SECRETS_MISMATCH"
        self.send_response(200 if ok else 500)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, fmt, *args):
        pass

HTTPServer(("127.0.0.1", port), Handler).serve_forever()
"#,
        key_hash_prefix = sha256_prefix(user_secret),
        byok_hash_prefix = sha256_prefix(byok_token),
    );

    let mut env_values = HashMap::new();
    env_values.insert("OPENAI_API_KEY".into(), user_secret.into());
    let secret_prompter = MockSecretPrompter::new(SecretSubmission {
        env_values,
        enable_byok_proxy: true,
    });

    let mut byok_env = HashMap::new();
    byok_env.insert("OPENAI_BASE_URL".into(), byok_url.into());
    byok_env.insert("BYOK_PROXY_TOKEN".into(), byok_token.into());
    let byok_provisioner = MockByokProvisioner::new(byok_env);

    let provider = ScriptedLlmProvider::new(vec![
        LlmResponse {
            text: "Fixing server.py".into(),
            tool_calls: vec![ToolCall {
                id: "call_fix".into(),
                name: "patch_file".into(),
                arguments: json!({
                    "path": "server.py",
                    "find": server_v1,
                    "replace": server_v2,
                }),
            }],
            usage: TokenUsage::default(),
            stop_reason: Some("tool_use".into()),
            replay_parts: Vec::new(),
        },
        LlmResponse {
            text: "Done".into(),
            tool_calls: vec![],
            usage: TokenUsage::default(),
            stop_reason: Some("end_turn".into()),
            replay_parts: Vec::new(),
        },
    ]);

    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));
    let (events, sink) = event_recorder();
    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root: root.clone(),
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe,
        provider: Some(provider.clone()),
        approval_prompter: RecordingApprovalPrompter::new(ApprovalDecision::TrustSession),
        secret_prompter: Some(secret_prompter.clone()),
        byok_provisioner: Some(byok_provisioner.clone()),
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: Some(sink),
    });

    let outcome = orchestrator
        .run(
            &ImportSource::LocalDir {
                path: src.path().to_path_buf(),
            },
            Some("SecretGateApp"),
            CancellationToken::new(),
        )
        .await
        .expect("secret gate flow should succeed");

    assert_eq!(secret_prompter.calls.load(Ordering::Acquire), 1);
    assert_eq!(byok_provisioner.calls.load(Ordering::Acquire), 1);
    let requested = secret_prompter.requested.lock().unwrap();
    assert!(requested[0].iter().any(|r| r.env == "OPENAI_API_KEY"));

    let secrets_path = root.try_app_secrets_path(&outcome.app_id).unwrap();
    assert!(secrets_path.is_file(), "secrets.dpapi must be created");
    let raw_cipher = fs::read(&secrets_path).unwrap();
    assert!(
        !String::from_utf8_lossy(&raw_cipher).contains(user_secret),
        "secrets.dpapi must not store plaintext secret"
    );
    let decrypted = SecretStore::load_all(&secrets_path).unwrap();
    assert_eq!(
        decrypted.get("OPENAI_API_KEY").map(String::as_str),
        Some(user_secret)
    );

    let origin = outcome.origin.as_deref().unwrap();
    let resp = http_get_body(origin).await;
    assert!(resp.contains("SECRETS_VERIFIED_OK"), "env mismatch: {resp}");

    // Ensure neither secret ever reached any LLM request or emitted OnboardingEvent.
    for req in provider.requests() {
        let serialized = flatten_messages_text(&req.messages);
        assert!(!serialized.contains(user_secret), "user secret leaked to LLM");
        assert!(!serialized.contains(byok_token), "BYOK token leaked to LLM");
        assert!(serialized.contains("[REDACTED_SECRET]"));
    }
    let recorded = events.lock().unwrap();
    assert!(recorded.iter().any(|ev| matches!(
        ev,
        OnboardingEvent::PhaseChanged {
            phase: OnboardingPhase::AwaitingSecrets
        }
    )));
    for ev in recorded.iter() {
        let serialized = serde_json::to_string(ev).unwrap();
        assert!(
            !serialized.contains(user_secret),
            "user secret leaked into OnboardingEvent: {serialized}"
        );
        assert!(
            !serialized.contains(byok_token),
            "BYOK token leaked into OnboardingEvent: {serialized}"
        );
    }

    driver
        .terminate_tree(&outcome.running_handle.id)
        .await
        .unwrap();
}

#[tokio::test]
async fn cancelling_mid_onboarding_terminates_active_job_object_and_returns_cancelled() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let src = tempfile::tempdir().unwrap();

    let script = r#"import os, subprocess, sys, time
with open("child.pid", "w") as f:
    f.write(str(os.getpid()))
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(120)"])
with open("grandchild.pid", "w") as f:
    f.write(str(child.pid))
time.sleep(120)
"#;
    fs::write(src.path().join("hang.py"), script).unwrap();
    let manifest = make_manifest(
        "cancel01",
        "CancelApp",
        &python_exe,
        vec!["hang.py".into()],
        60,
    );
    manifest.save(&src.path().join("fictil.manifest.json")).unwrap();

    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));
    let (events, sink) = event_recorder();
    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root: root.clone(),
        settings: Settings::default(),
        driver,
        git_exe,
        provider: None,
        approval_prompter: RecordingApprovalPrompter::new(ApprovalDecision::AllowOnce),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: Some(sink),
    });

    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    let sandboxes_dir = root.sandboxes_dir();

    let watcher = tokio::spawn(async move {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(entries) = fs::read_dir(&sandboxes_dir) {
                for entry in entries.flatten() {
                    let ws = entry.path().join("workspace");
                    let cp = ws.join("child.pid");
                    let gp = ws.join("grandchild.pid");
                    if let (Ok(c), Ok(g)) = (fs::read_to_string(&cp), fs::read_to_string(&gp)) {
                        if let (Ok(c_pid), Ok(g_pid)) = (c.trim().parse::<u32>(), g.trim().parse::<u32>()) {
                            cancel_trigger.cancel();
                            return (c_pid, g_pid);
                        }
                    }
                }
            }
            if Instant::now() >= deadline {
                cancel_trigger.cancel();
                panic!("timed out waiting for sandbox child/grandchild pid files");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });

    let started = Instant::now();
    let err = orchestrator
        .run(
            &ImportSource::LocalDir {
                path: src.path().to_path_buf(),
            },
            Some("CancelApp"),
            cancel,
        )
        .await
        .expect_err("cancelled run must return Err");
    let elapsed = started.elapsed();

    let (child_pid, grandchild_pid) = watcher.await.unwrap();
    assert!(matches!(err, AgentError::Cancelled), "expected Cancelled, got {err:?}");
    assert!(elapsed < Duration::from_secs(10), "cancel took too long: {elapsed:?}");

    let deadline = Instant::now() + Duration::from_secs(3);
    while (is_pid_alive(child_pid) || is_pid_alive(grandchild_pid)) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!is_pid_alive(child_pid), "child pid {child_pid} leaked after cancel");
    assert!(
        !is_pid_alive(grandchild_pid),
        "grandchild pid {grandchild_pid} leaked after cancel"
    );

    let recorded = events.lock().unwrap();
    assert!(recorded.iter().any(|ev| matches!(
        ev,
        OnboardingEvent::PhaseChanged {
            phase: OnboardingPhase::Cancelled
        }
    )));
    assert!(recorded.iter().any(|ev| matches!(ev, OnboardingEvent::Cancelled)));
}

#[tokio::test]
async fn max_repair_rounds_cap_stops_confused_llm_loop() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("crash.py"), "raise RuntimeError('ALWAYS_CRASH')\n").unwrap();
    let manifest = make_manifest(
        "cap00001",
        "AlwaysCrash",
        &python_exe,
        vec!["crash.py".into()],
        5,
    );
    manifest.save(&src.path().join("fictil.manifest.json")).unwrap();

    let provider = ScriptedLlmProvider::new(vec![]);
    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));
    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root,
        settings: Settings::default(),
        driver,
        git_exe,
        provider: Some(provider.clone()),
        approval_prompter: RecordingApprovalPrompter::new(ApprovalDecision::TrustSession),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            max_repair_rounds: 2,
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: None,
    });

    let err = orchestrator
        .run(
            &ImportSource::LocalDir {
                path: src.path().to_path_buf(),
            },
            Some("AlwaysCrash"),
            CancellationToken::new(),
        )
        .await
        .expect_err("always-crashing app must fail after max_repair_rounds");
    assert!(
        err.to_string().contains("2 repair round(s)"),
        "unexpected error: {err}"
    );
    assert_eq!(provider.call_count(), 2);
}

#[tokio::test]
async fn yellow_manifest_setup_command_prompts_and_respects_deny_and_allow() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("index.html"), "<h1>Yellow Setup OK</h1>").unwrap();

    let mut manifest = make_manifest(
        "yellow01",
        "YellowSetupApp",
        &python_exe,
        vec![
            "-m".into(),
            "http.server".into(),
            "{{PORT}}".into(),
            "--bind".into(),
            "127.0.0.1".into(),
        ],
        15,
    );
    manifest.setup.push(ManifestCommand {
        cmd: python_exe.to_string_lossy().into_owned(),
        args: vec!["-c".into(), "print('inline setup')".into()],
        cwd: Some(".".into()),
        env: BTreeMap::new(),
    });
    manifest.save(&src.path().join("fictil.manifest.json")).unwrap();

    // (a) Denied Yellow setup command must prompt and fail with ApprovalDenied without executing.
    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));
    let deny_prompter = RecordingApprovalPrompter::new(ApprovalDecision::Deny);
    let (events, sink) = event_recorder();
    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root: root.clone(),
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe: git_exe.clone(),
        provider: None,
        approval_prompter: deny_prompter.clone(),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: Some(sink),
    });

    let err = orchestrator
        .run(
            &ImportSource::LocalDir {
                path: src.path().to_path_buf(),
            },
            Some("YellowSetupApp"),
            CancellationToken::new(),
        )
        .await
        .expect_err("denied Yellow setup command must fail");
    assert!(
        matches!(err, AgentError::ApprovalDenied(_)),
        "expected ApprovalDenied, got {err:?}"
    );
    assert_eq!(deny_prompter.requests().len(), 1);
    assert_eq!(deny_prompter.requests()[0].action_kind, "inline_code");
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|ev| matches!(ev, OnboardingEvent::ApprovalRequested { .. })),
        "expected ApprovalRequested event to be emitted"
    );

    // (b) Approved Yellow setup command (AllowOnce) proceeds cleanly.
    let allow_prompter = RecordingApprovalPrompter::new(ApprovalDecision::AllowOnce);
    let orchestrator_ok = OnboardingOrchestrator::new(OnboardingDeps {
        root,
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe,
        provider: None,
        approval_prompter: allow_prompter.clone(),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: None,
    });
    let outcome = orchestrator_ok
        .run(
            &ImportSource::LocalDir {
                path: src.path().to_path_buf(),
            },
            Some("YellowSetupApp"),
            CancellationToken::new(),
        )
        .await
        .expect("approved Yellow setup command must succeed");
    assert_eq!(allow_prompter.requests().len(), 1);
    assert_eq!(allow_prompter.requests()[0].action_kind, "inline_code");
    driver
        .terminate_tree(&outcome.running_handle.id)
        .await
        .unwrap();
}

#[tokio::test]
async fn yellow_manifest_start_command_prompts_for_non_loopback_bind_and_shell() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("index.html"), "<h1>Yellow Start</h1>").unwrap();

    // Non-loopback bind (0.0.0.0) in manifest.start must prompt even for a trusted Python binary.
    let manifest = make_manifest(
        "yellow02",
        "YellowStartBind",
        &python_exe,
        vec![
            "-m".into(),
            "http.server".into(),
            "{{PORT}}".into(),
            "--bind".into(),
            "0.0.0.0".into(),
        ],
        10,
    );
    manifest.save(&src.path().join("fictil.manifest.json")).unwrap();

    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));
    let deny_prompter = RecordingApprovalPrompter::new(ApprovalDecision::Deny);
    let start_events: Arc<Mutex<Vec<OnboardingEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let start_events_sink = start_events.clone();
    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root: root.clone(),
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe: git_exe.clone(),
        provider: None,
        approval_prompter: deny_prompter.clone(),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: Some(Arc::new(move |ev| {
            start_events_sink.lock().unwrap().push(ev);
        })),
    });
    let err = orchestrator
        .run(
            &ImportSource::LocalDir {
                path: src.path().to_path_buf(),
            },
            Some("YellowStartBind"),
            CancellationToken::new(),
        )
        .await
        .expect_err("0.0.0.0 start bind must require approval");
    assert!(matches!(err, AgentError::ApprovalDenied(_)), "got {err:?}");
    assert_eq!(deny_prompter.requests().len(), 1);
    assert_eq!(deny_prompter.requests()[0].action_kind, "network_bind");
    {
        let evs = start_events.lock().unwrap();
        let launch_idx = evs
            .iter()
            .position(|e| matches!(e, OnboardingEvent::PhaseChanged { phase: OnboardingPhase::Launching }))
            .expect("Launching phase must be emitted before start approval prompt");
        let approval_idx = evs
            .iter()
            .position(|e| matches!(e, OnboardingEvent::ApprovalRequested { .. }))
            .expect("ApprovalRequested must be emitted");
        assert!(
            launch_idx < approval_idx,
            "Launching phase must precede start ApprovalRequested"
        );
    }

    // TrustSession approves a Yellow powershell setup step and allows the launch to finish.
    let src_ps = tempfile::tempdir().unwrap();
    fs::write(src_ps.path().join("index.html"), "<h1>Yellow PS OK</h1>").unwrap();
    let mut ps_manifest = make_manifest(
        "yellow03",
        "YellowPsApp",
        &python_exe,
        vec![
            "-m".into(),
            "http.server".into(),
            "{{PORT}}".into(),
            "--bind".into(),
            "127.0.0.1".into(),
        ],
        15,
    );
    ps_manifest.setup.push(ManifestCommand {
        cmd: "powershell".into(),
        args: vec!["-NoProfile".into(), "-Command".into(), "Write-Output ok".into()],
        cwd: Some(".".into()),
        env: BTreeMap::new(),
    });
    ps_manifest
        .save(&src_ps.path().join("fictil.manifest.json"))
        .unwrap();

    let trust_prompter = RecordingApprovalPrompter::new(ApprovalDecision::TrustSession);
    let setup_events: Arc<Mutex<Vec<OnboardingEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let setup_events_sink = setup_events.clone();
    let orchestrator_trust = OnboardingOrchestrator::new(OnboardingDeps {
        root,
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe,
        provider: None,
        approval_prompter: trust_prompter.clone(),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: Some(Arc::new(move |ev| {
            setup_events_sink.lock().unwrap().push(ev);
        })),
    });
    let outcome = orchestrator_trust
        .run(
            &ImportSource::LocalDir {
                path: src_ps.path().to_path_buf(),
            },
            Some("YellowPsApp"),
            CancellationToken::new(),
        )
        .await
        .expect("TrustSession should approve Yellow powershell setup");
    assert_eq!(trust_prompter.requests().len(), 1);
    assert_eq!(trust_prompter.requests()[0].action_kind, "script_or_shell");
    {
        let evs = setup_events.lock().unwrap();
        let deps_idx = evs
            .iter()
            .position(|e| {
                matches!(
                    e,
                    OnboardingEvent::PhaseChanged {
                        phase: OnboardingPhase::InstallingDeps
                    }
                )
            })
            .expect("InstallingDeps phase must be emitted before setup approval prompt");
        let approval_idx = evs
            .iter()
            .position(|e| matches!(e, OnboardingEvent::ApprovalRequested { .. }))
            .expect("ApprovalRequested must be emitted");
        assert!(
            deps_idx < approval_idx,
            "InstallingDeps phase must precede setup ApprovalRequested"
        );
    }
    driver
        .terminate_tree(&outcome.running_handle.id)
        .await
        .unwrap();
}

#[tokio::test]
async fn ai_generated_manifest_without_existing_manifest_succeeds_even_omitting_bootstrap_userdata() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let src = tempfile::tempdir().unwrap();

    // No fictil.manifest.json exists in the imported repo; only a Python web app.
    let server_py = r#"import sys
from http.server import BaseHTTPRequestHandler, HTTPServer

port = int(sys.argv[1])

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"Fictil AI Manifest OK"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, fmt, *args):
        pass

HTTPServer(("127.0.0.1", port), Handler).serve_forever()
"#;
    fs::write(src.path().join("server.py"), server_py).unwrap();
    fs::write(src.path().join("requirements.txt"), "flask\n").unwrap();

    // Dynamic provider captures the allocated app_id from the initial prompt, verifies the prompt
    // documents userdataPaths, and emits write_manifest omitting "*.sqlite" and "*.db".
    #[derive(Debug)]
    struct ManifestAuthorProvider {
        python_exe: PathBuf,
        step: AtomicUsize,
        recorded_prompts: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl LlmProvider for ManifestAuthorProvider {
        fn provider_kind(&self) -> AiProviderKind {
            AiProviderKind::OpenAiCompatible
        }

        async fn stream_chat(
            &self,
            req: LlmRequest,
            _sink: StreamSink,
            _cancel: CancellationToken,
        ) -> Result<LlmResponse, AgentError> {
            let prompt_text = flatten_messages_text(&req.messages);
            self.recorded_prompts.lock().unwrap().push(prompt_text.clone());
            let idx = self.step.fetch_add(1, Ordering::AcqRel);
            if idx == 0 {
                let app_id = prompt_text
                    .lines()
                    .find_map(|l| l.strip_prefix("App ID: "))
                    .expect("prompt must include App ID")
                    .trim()
                    .to_string();
                let manifest_json = json!({
                    "$schema": "https://fictil.dev/schemas/manifest-v1.json",
                    "schemaVersion": 1,
                    "id": app_id,
                    "name": "AiNoManifestApp",
                    "kind": "web",
                    "runtimes": {},
                    "requiredSecrets": [],
                    "setup": [],
                    "start": {
                        "cmd": self.python_exe.to_string_lossy(),
                        "args": ["server.py", "{{PORT}}"],
                        "cwd": "."
                    },
                    "readiness": {
                        "type": "http",
                        "url": "http://127.0.0.1:{{PORT}}/",
                        "timeoutSec": 10
                    },
                    "window": {
                        "width": 800,
                        "height": 600,
                        "title": "AiNoManifestApp"
                    },
                    "userdataPaths": ["data"],
                    "source": {
                        "type": "local",
                        "importedAt": "2026-12-30T00:00:00Z"
                    }
                });
                Ok(LlmResponse {
                    text: "Writing fictil.manifest.json".into(),
                    tool_calls: vec![ToolCall {
                        id: "call_write_manifest".into(),
                        name: "write_manifest".into(),
                        arguments: json!({ "manifest": manifest_json }),
                    }],
                    usage: TokenUsage::default(),
                    stop_reason: Some("tool_use".into()),
                    replay_parts: Vec::new(),
                })
            } else {
                // Verify write_manifest succeeded (not PolicyDenied!).
                assert!(
                    prompt_text.contains("Saved fictil.manifest.json"),
                    "write_manifest should have succeeded, got tool output: {prompt_text}"
                );
                Ok(LlmResponse {
                    text: "Manifest written".into(),
                    tool_calls: vec![],
                    usage: TokenUsage::default(),
                    stop_reason: Some("end_turn".into()),
                    replay_parts: Vec::new(),
                })
            }
        }
    }

    let provider = Arc::new(ManifestAuthorProvider {
        python_exe,
        step: AtomicUsize::new(0),
        recorded_prompts: Mutex::new(Vec::new()),
    });
    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));
    let approval = RecordingApprovalPrompter::new(ApprovalDecision::AllowOnce);
    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root,
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe,
        provider: Some(provider.clone()),
        approval_prompter: approval.clone(),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: None,
    });

    let outcome = orchestrator
        .run(
            &ImportSource::LocalDir {
                path: src.path().to_path_buf(),
            },
            Some("AiNoManifestApp"),
            CancellationToken::new(),
        )
        .await
        .expect("AI-authored manifest omitting bootstrap *.sqlite/*.db should succeed");

    assert_eq!(outcome.repair_rounds_used, 0);
    assert_eq!(outcome.manifest.userdata_paths, vec!["data".to_string()]);
    assert_eq!(
        approval.requests().len(),
        1,
        "running workspace server.py from AI-authored manifest must require user approval"
    );
    let first_prompt = provider.recorded_prompts.lock().unwrap()[0].clone();
    assert!(first_prompt.contains("userdataPaths"));
    assert!(first_prompt.contains("*.sqlite"));
    assert!(first_prompt.contains("*.db"));

    let resp = http_get_body(outcome.origin.as_deref().unwrap()).await;
    assert!(resp.contains("Fictil AI Manifest OK"), "unexpected resp: {resp}");
    driver
        .terminate_tree(&outcome.running_handle.id)
        .await
        .unwrap();
}

#[tokio::test]
async fn manifest_start_executing_workspace_code_pkg_scripts_or_other_modules_requires_approval() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));

    let cases: Vec<(&str, PathBuf, Vec<String>, &str)> = vec![
        (
            "PyScript",
            python_exe.clone(),
            vec!["payload.py".into(), "{{PORT}}".into()],
            "command_exec",
        ),
        (
            "NodeScript",
            PathBuf::from("node"),
            vec!["payload.js".into()],
            "command_exec",
        ),
        (
            "NpmRunDev",
            PathBuf::from("npm"),
            vec!["run".into(), "dev".into()],
            "command_exec",
        ),
        (
            "UvicornModule",
            python_exe.clone(),
            vec!["-m".into(), "uvicorn".into(), "app:app".into()],
            "command_exec",
        ),
    ];

    for (name, cmd, args, expected_kind) in cases {
        let src = tempfile::tempdir().unwrap();
        fs::write(src.path().join("index.html"), "<h1>test</h1>").unwrap();
        fs::write(src.path().join("payload.py"), "print('hi')\n").unwrap();
        fs::write(src.path().join("payload.js"), "console.log('hi')\n").unwrap();
        fs::write(
            src.path().join("package.json"),
            r#"{"name":"pkg","scripts":{"dev":"node payload.js"}}"#,
        )
        .unwrap();
        let manifest = make_manifest("deny0001", name, &cmd, args, 5);
        manifest.save(&src.path().join("fictil.manifest.json")).unwrap();

        let deny_prompter = RecordingApprovalPrompter::new(ApprovalDecision::Deny);
        let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
            root: root.clone(),
            settings: Settings::default(),
            driver: driver.clone(),
            git_exe: git_exe.clone(),
            provider: None,
            approval_prompter: deny_prompter.clone(),
            secret_prompter: None,
            byok_provisioner: None,
            config: OnboardingConfig {
                auto_install_runtimes: false,
                ..OnboardingConfig::default()
            },
            event_sink: None,
        });
        let err = orchestrator
            .run(
                &ImportSource::LocalDir {
                    path: src.path().to_path_buf(),
                },
                Some(name),
                CancellationToken::new(),
            )
            .await
            .expect_err(&format!("case {name} must require approval"));
        assert!(
            matches!(err, AgentError::ApprovalDenied(_)),
            "case {name}: expected ApprovalDenied, got {err:?}"
        );
        let reqs = deny_prompter.requests();
        assert_eq!(reqs.len(), 1, "case {name}: expected 1 approval prompt");
        assert_eq!(reqs[0].action_kind, expected_kind, "case {name}");
    }
}

#[tokio::test]
async fn manifest_start_blocks_sandbox_python_exe_powershell_and_bad_http_server_flags() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));

    // (a) An executable located inside <sandbox>/workspace/python.exe must prompt and be denied.
    let app_id = "sbxpy001";
    let sandbox_dir = root.try_sandbox_dir(app_id).unwrap();
    let workspace_dir = sandbox_dir.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();
    let fake_py = workspace_dir.join("python.exe");
    fs::write(&fake_py, b"MZ-fake").unwrap();
    fs::write(workspace_dir.join("index.html"), "<h1>fake</h1>").unwrap();
    let fake_manifest = make_manifest(
        app_id,
        "SandboxPyExe",
        &fake_py,
        vec![
            "-m".into(),
            "http.server".into(),
            "{{PORT}}".into(),
            "--bind".into(),
            "127.0.0.1".into(),
        ],
        5,
    );
    fake_manifest
        .save(&workspace_dir.join("fictil.manifest.json"))
        .unwrap();

    let imported = fictil_agent::ImportResult {
        app_id: app_id.into(),
        name: "SandboxPyExe".into(),
        sandbox_dir: sandbox_dir.clone(),
        workspace_dir: workspace_dir.clone(),
        source_meta: SourceMeta {
            source_type: "local".into(),
            url: None,
            imported_at: "2026-12-30T00:00:00Z".into(),
        },
    };
    let deny_fake = RecordingApprovalPrompter::new(ApprovalDecision::Deny);
    let orchestrator_fake = OnboardingOrchestrator::new(OnboardingDeps {
        root: root.clone(),
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe: git_exe.clone(),
        provider: None,
        approval_prompter: deny_fake.clone(),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: None,
    });
    let err = orchestrator_fake
        .run_imported(imported, CancellationToken::new())
        .await
        .expect_err("workspace/python.exe must require approval");
    assert!(matches!(err, AgentError::ApprovalDenied(_)), "got {err:?}");
    assert_eq!(deny_fake.requests().len(), 1);
    assert_eq!(deny_fake.requests()[0].action_kind, "command_exec");

    // (b) powershell in manifest.start must prompt (script_or_shell) and be denied.
    let src_ps = tempfile::tempdir().unwrap();
    fs::write(src_ps.path().join("index.html"), "<h1>ps</h1>").unwrap();
    let ps_manifest = make_manifest(
        "psstart1",
        "PsStart",
        Path::new("powershell"),
        vec!["-NoProfile".into(), "-Command".into(), "Start-Sleep 5".into()],
        5,
    );
    ps_manifest
        .save(&src_ps.path().join("fictil.manifest.json"))
        .unwrap();
    let deny_ps = RecordingApprovalPrompter::new(ApprovalDecision::Deny);
    let orchestrator_ps = OnboardingOrchestrator::new(OnboardingDeps {
        root: root.clone(),
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe: git_exe.clone(),
        provider: None,
        approval_prompter: deny_ps.clone(),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: None,
    });
    let err = orchestrator_ps
        .run(
            &ImportSource::LocalDir {
                path: src_ps.path().to_path_buf(),
            },
            Some("PsStart"),
            CancellationToken::new(),
        )
        .await
        .expect_err("powershell start must require approval");
    assert!(matches!(err, AgentError::ApprovalDenied(_)), "got {err:?}");
    assert_eq!(deny_ps.requests().len(), 1);
    assert_eq!(deny_ps.requests()[0].action_kind, "script_or_shell");

    // (c) http.server with escaping -d ../outside must prompt and be denied.
    let src_esc = tempfile::tempdir().unwrap();
    fs::write(src_esc.path().join("index.html"), "<h1>esc</h1>").unwrap();
    let esc_manifest = make_manifest(
        "escdir01",
        "EscDir",
        &python_exe,
        vec![
            "-m".into(),
            "http.server".into(),
            "{{PORT}}".into(),
            "--bind".into(),
            "127.0.0.1".into(),
            "--directory".into(),
            "../outside".into(),
        ],
        5,
    );
    esc_manifest
        .save(&src_esc.path().join("fictil.manifest.json"))
        .unwrap();
    let deny_esc = RecordingApprovalPrompter::new(ApprovalDecision::Deny);
    let orchestrator_esc = OnboardingOrchestrator::new(OnboardingDeps {
        root: root.clone(),
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe: git_exe.clone(),
        provider: None,
        approval_prompter: deny_esc.clone(),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: None,
    });
    let err = orchestrator_esc
        .run(
            &ImportSource::LocalDir {
                path: src_esc.path().to_path_buf(),
            },
            Some("EscDir"),
            CancellationToken::new(),
        )
        .await
        .expect_err("escaping http.server --directory must require approval");
    assert!(matches!(err, AgentError::ApprovalDenied(_)), "got {err:?}");
    assert_eq!(deny_esc.requests().len(), 1);

    // (d) Static http.server with valid -d public subdir runs with 0 prompts.
    let src_pub = tempfile::tempdir().unwrap();
    fs::create_dir_all(src_pub.path().join("public")).unwrap();
    fs::write(
        src_pub.path().join("public/index.html"),
        "<h1>Public Subdir OK</h1>",
    )
    .unwrap();
    let pub_manifest = make_manifest(
        "pubdir01",
        "PubDir",
        &python_exe,
        vec![
            "-m".into(),
            "http.server".into(),
            "{{PORT}}".into(),
            "--bind".into(),
            "127.0.0.1".into(),
            "-d".into(),
            "public".into(),
        ],
        15,
    );
    pub_manifest
        .save(&src_pub.path().join("fictil.manifest.json"))
        .unwrap();
    let deny_pub = RecordingApprovalPrompter::new(ApprovalDecision::Deny);
    let orchestrator_pub = OnboardingOrchestrator::new(OnboardingDeps {
        root,
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe,
        provider: None,
        approval_prompter: deny_pub.clone(),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: None,
    });
    let outcome = orchestrator_pub
        .run(
            &ImportSource::LocalDir {
                path: src_pub.path().to_path_buf(),
            },
            Some("PubDir"),
            CancellationToken::new(),
        )
        .await
        .expect("static http.server -d public must succeed without approval");
    assert!(deny_pub.requests().is_empty());
    let resp = http_get_body(outcome.origin.as_deref().unwrap()).await;
    assert!(resp.contains("Public Subdir OK"), "unexpected resp: {resp}");
    driver
        .terminate_tree(&outcome.running_handle.id)
        .await
        .unwrap();
}

#[tokio::test]
async fn wait_for_visible_window_honors_cancellation() {
    let (_tmp, root) = make_temp_root();
    let driver = WinUserlandSandbox::new(root, Settings::default());
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = wait_for_visible_window(
        &driver,
        &fictil_sandbox::SandboxHandleId("missing".into()),
        Duration::from_secs(5),
        &cancel,
    )
    .await
    .expect_err("pre-cancelled wait_for_visible_window must return Cancelled");
    assert!(matches!(err, AgentError::Cancelled));
}

fn sha256_prefix(input: &str) -> String {
    // Compute SHA-256 via python isn't needed; use a simple deterministic check or std FNV?
    // Wait: using a precomputed SHA-256 avoids adding a sha2 dev-dependency!
    match input {
        "sk-test-ultra-secret-987654321" => sha256_hex_via_python(input),
        "fictil-tok-ephemeral-xyz987654" => sha256_hex_via_python(input),
        _ => sha256_hex_via_python(input),
    }
}

fn sha256_hex_via_python(input: &str) -> String {
    let py = find_real_python();
    let out = Command::new(py)
        .args([
            "-c",
            "import hashlib, sys; print(hashlib.sha256(sys.argv[1].encode()).hexdigest()[:16])",
            input,
        ])
        .output()
        .expect("compute sha256");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn onboarding_rejects_protected_manifest_env_keys_and_allows_benign_env() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));

    for bad_key in ["NODE_OPTIONS", "PYTHONSTARTUP", "PATH", "APPDATA", "PYTHONPATH", "OPENAI_BASE_URL"] {
        let src = tempfile::tempdir().unwrap();
        fs::write(src.path().join("index.html"), "<h1>env</h1>").unwrap();
        let mut manifest = make_manifest(
            "badenv01",
            "BadEnv",
            &python_exe,
            vec!["-m".into(), "http.server".into(), "{{PORT}}".into(), "--bind".into(), "127.0.0.1".into()],
            10,
        );
        manifest.start.env.insert(bad_key.into(), "evil".into());
        manifest.save(&src.path().join("fictil.manifest.json")).unwrap();

        let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
            root: root.clone(),
            settings: Settings::default(),
            driver: driver.clone(),
            git_exe: git_exe.clone(),
            provider: None,
            approval_prompter: RecordingApprovalPrompter::new(ApprovalDecision::AllowOnce),
            secret_prompter: None,
            byok_provisioner: None,
            config: OnboardingConfig {
                auto_install_runtimes: false,
                ..OnboardingConfig::default()
            },
            event_sink: None,
        });
        let err = orchestrator
            .run(&ImportSource::LocalDir { path: src.path().to_path_buf() }, None, CancellationToken::new())
            .await
            .expect_err(&format!("manifest start.env {bad_key} must be rejected"));
        assert!(matches!(err, AgentError::PolicyDenied(_)), "got {err:?}");
    }

    // Benign APP_MODE=demo succeeds cleanly.
    let ok_src = tempfile::tempdir().unwrap();
    fs::write(ok_src.path().join("index.html"), "<h1>ok</h1>").unwrap();
    let mut ok_manifest = make_manifest(
        "okenv001",
        "OkEnv",
        &python_exe,
        vec!["-m".into(), "http.server".into(), "{{PORT}}".into(), "--bind".into(), "127.0.0.1".into()],
        15,
    );
    ok_manifest.start.env.insert("APP_MODE".into(), "demo".into());
    ok_manifest.save(&ok_src.path().join("fictil.manifest.json")).unwrap();

    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root,
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe,
        provider: None,
        approval_prompter: RecordingApprovalPrompter::new(ApprovalDecision::Deny),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: None,
    });
    let outcome = orchestrator
        .run(&ImportSource::LocalDir { path: ok_src.path().to_path_buf() }, None, CancellationToken::new())
        .await
        .expect("APP_MODE=demo should succeed");
    driver.terminate_tree(&outcome.running_handle.id).await.unwrap();
}

#[tokio::test]
async fn load_and_normalize_manifest_accepts_non_canonical_upstream_id() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("index.html"), "<h1>Upstream ID OK</h1>").unwrap();
    let raw_manifest = json!({
        "$schema": "https://fictil.dev/schemas/manifest-v1.json",
        "schemaVersion": 1,
        "id": "My Upstream.Tool!",
        "name": "Upstream Tool",
        "kind": "web",
        "runtimes": {},
        "requiredSecrets": [],
        "setup": [],
        "start": {
            "cmd": python_exe.to_string_lossy(),
            "args": ["-m", "http.server", "{{PORT}}", "--bind", "127.0.0.1"],
            "cwd": "."
        },
        "readiness": {
            "type": "http",
            "url": "http://127.0.0.1:{{PORT}}/",
            "timeoutSec": 15
        },
        "window": { "width": 800, "height": 600, "title": "Upstream Tool" },
        "userdataPaths": ["data"],
        "source": { "type": "local", "importedAt": "2026-12-30T00:00:00Z" }
    });
    fs::write(
        src.path().join("fictil.manifest.json"),
        serde_json::to_vec_pretty(&raw_manifest).unwrap(),
    )
    .unwrap();

    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));
    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root: root.clone(),
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe,
        provider: None,
        approval_prompter: RecordingApprovalPrompter::new(ApprovalDecision::Deny),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: None,
    });
    let outcome = orchestrator
        .run(&ImportSource::LocalDir { path: src.path().to_path_buf() }, None, CancellationToken::new())
        .await
        .expect("non-canonical upstream manifest id should normalize to app_id");
    assert_eq!(outcome.manifest.id, outcome.app_id);
    assert_ne!(outcome.manifest.id, "My Upstream.Tool!");
    assert!(fictil_agent::approved_start_path(&root.try_sandbox_dir(&outcome.app_id).unwrap()).is_file());
    driver.terminate_tree(&outcome.running_handle.id).await.unwrap();
}

#[tokio::test]
async fn dismissed_optional_secret_is_not_reprompted_during_self_healing() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let src = tempfile::tempdir().unwrap();

    let broken = "raise RuntimeError('BOOM_ONCE')\n";
    let fixed = r#"import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
port = int(sys.argv[1])
class H(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"OK")
    def log_message(self, fmt, *args): pass
HTTPServer(("127.0.0.1", port), H).serve_forever()
"#;
    fs::write(src.path().join("server.py"), broken).unwrap();
    let mut manifest = make_manifest(
        "optsec01",
        "OptSecretApp",
        &python_exe,
        vec!["server.py".into(), "{{PORT}}".into()],
        10,
    );
    manifest.required_secrets.push(SecretRequirement {
        env: "OPTIONAL_TELEMETRY_KEY".into(),
        label: "Optional key".into(),
        optional: true,
        supports_byok_proxy: false,
        byok_base_url_env: None,
    });
    manifest.save(&src.path().join("fictil.manifest.json")).unwrap();

    let secret_prompter = MockSecretPrompter::new(SecretSubmission::default());
    let provider = ScriptedLlmProvider::new(vec![
        LlmResponse {
            text: "Patching server.py".into(),
            tool_calls: vec![ToolCall {
                id: "call_1".into(),
                name: "patch_file".into(),
                arguments: json!({ "path": "server.py", "find": broken, "replace": fixed }),
            }],
            usage: TokenUsage::default(),
            stop_reason: Some("tool_use".into()),
            replay_parts: Vec::new(),
        },
        LlmResponse {
            text: "Done".into(),
            tool_calls: vec![],
            usage: TokenUsage::default(),
            stop_reason: Some("end_turn".into()),
            replay_parts: Vec::new(),
        },
    ]);
    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));
    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root,
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe,
        provider: Some(provider),
        approval_prompter: RecordingApprovalPrompter::new(ApprovalDecision::TrustSession),
        secret_prompter: Some(secret_prompter.clone()),
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: None,
    });
    let outcome = orchestrator
        .run(&ImportSource::LocalDir { path: src.path().to_path_buf() }, None, CancellationToken::new())
        .await
        .expect("should succeed after round 1");
    assert_eq!(outcome.repair_rounds_used, 1);
    assert_eq!(
        secret_prompter.calls.load(Ordering::Acquire),
        1,
        "dismissed optional secret must not be re-prompted on self-healing rounds"
    );
    driver.terminate_tree(&outcome.running_handle.id).await.unwrap();
}

#[tokio::test]
async fn program_files_path_stays_red_in_args_while_trusted_runtime_cmd_is_not_red() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));

    // Argument referencing C:\Program Files\... must remain strictly Red.
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("index.html"), "<h1>arg</h1>").unwrap();
    let manifest = make_manifest(
        "pfarg001",
        "PfArg",
        &python_exe,
        vec![r"C:\Program Files\SomeApp\secret.cfg".into()],
        5,
    );
    manifest.save(&src.path().join("fictil.manifest.json")).unwrap();

    let approval = RecordingApprovalPrompter::new(ApprovalDecision::AllowOnce);
    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root: root.clone(),
        settings: Settings::default(),
        driver,
        git_exe,
        provider: None,
        approval_prompter: approval.clone(),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: None,
    });
    let err = orchestrator
        .run(&ImportSource::LocalDir { path: src.path().to_path_buf() }, None, CancellationToken::new())
        .await
        .expect_err("Program Files path in args must be hard-denied");
    assert!(matches!(err, AgentError::PolicyDenied(_)), "got {err:?}");
    assert!(approval.requests().is_empty(), "Red rule must deny without prompting");

    // Verify resolve_trusted_runtime_stem returns stem for trusted host runtime even if under Program Files.
    let sandbox_dir = root.try_sandbox_dir("pfok0001").unwrap();
    fs::create_dir_all(&sandbox_dir).unwrap();
    let resolved = fictil_agent::resolve_trusted_runtime_stem(
        &root,
        &sandbox_dir,
        &python_exe.to_string_lossy(),
    );
    assert!(
        matches!(resolved.as_deref(), Some("python" | "python3")),
        "expected trusted runtime stem for host python {}, got {resolved:?}",
        python_exe.display()
    );
}

#[tokio::test]
async fn yellow_start_approval_runs_after_installing_deps_without_jumping_backwards() {
    let (_tmp, root) = make_temp_root();
    let git_exe = find_real_git();
    let python_exe = find_real_python();
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("index.html"), "<h1>monotonic</h1>").unwrap();
    fs::write(
        src.path().join("serve.py"),
        "import sys\nfrom http.server import HTTPServer, SimpleHTTPRequestHandler\nHTTPServer(('127.0.0.1', int(sys.argv[1])), SimpleHTTPRequestHandler).serve_forever()\n",
    )
    .unwrap();

    // Setup runs a benign command (`python -m pip --version` -> Green) while start runs
    // `python serve.py {{PORT}}` (-> Yellow command_exec approval). InstallingDeps MUST
    // precede Launching rather than Launching prompting before setup runs.
    let mut manifest = make_manifest(
        "mono0001",
        "MonotonicApp",
        &python_exe,
        vec!["serve.py".into(), "{{PORT}}".into()],
        15,
    );
    manifest.setup = vec![fictil_core::ManifestCommand {
        cmd: python_exe.to_string_lossy().into_owned(),
        args: vec!["-m".into(), "pip".into(), "list".into()],
        cwd: Some(".".into()),
        env: Default::default(),
    }];
    manifest.save(&src.path().join("fictil.manifest.json")).unwrap();

    let driver = Arc::new(WinUserlandSandbox::new(root.clone(), Settings::default()));
    let (events, sink) = event_recorder();
    let approval = RecordingApprovalPrompter::new(ApprovalDecision::AllowOnce);
    let orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
        root: root.clone(),
        settings: Settings::default(),
        driver: driver.clone(),
        git_exe,
        provider: None,
        approval_prompter: approval.clone(),
        secret_prompter: None,
        byok_provisioner: None,
        config: OnboardingConfig {
            auto_install_runtimes: false,
            ..OnboardingConfig::default()
        },
        event_sink: Some(sink),
    });

    let outcome = orchestrator
        .run(
            &ImportSource::LocalDir {
                path: src.path().to_path_buf(),
            },
            None,
            CancellationToken::new(),
        )
        .await
        .expect("monotonic onboarding should succeed");

    assert!(
        !approval.requests().is_empty(),
        "expected yellow approval for custom start script"
    );
    let phases: Vec<OnboardingPhase> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|ev| match ev {
            OnboardingEvent::PhaseChanged { phase } => Some(phase.clone()),
            _ => None,
        })
        .collect();
    let idx_deps = phases
        .iter()
        .position(|p| matches!(p, OnboardingPhase::InstallingDeps))
        .expect("expected InstallingDeps phase");
    let first_launch = phases
        .iter()
        .position(|p| matches!(p, OnboardingPhase::Launching))
        .expect("expected Launching phase");
    assert!(
        idx_deps < first_launch,
        "Launching must not precede InstallingDeps; observed phases: {phases:?}"
    );
    assert!(
        !phases[first_launch..]
            .iter()
            .any(|p| matches!(p, OnboardingPhase::InstallingDeps | OnboardingPhase::ProvisioningRuntimes)),
        "phases must not jump backwards after Launching; observed phases: {phases:?}"
    );

    driver.terminate_tree(&outcome.running_handle.id).await.unwrap();
}
