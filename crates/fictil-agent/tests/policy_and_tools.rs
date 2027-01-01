use async_trait::async_trait;
use fictil_agent::policy::{
    ApprovalDecision, ApprovalPrompter, ApprovalRequest, PolicyDecision, ToolPolicyGate,
};
use fictil_agent::tools::WorkspaceToolbox;
use fictil_agent::AgentError;
use fictil_core::{FictilManifest, SecretRedactor, Settings, REDACTED_PLACEHOLDER};
use fictil_sandbox::{
    CommandOutput, CommandSpec, LaunchSpec, ProgressSink, RunningSandboxHandle,
    SandboxCapabilities, SandboxContext, SandboxDriver, SandboxError, SandboxHandleId,
};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

struct RecordingPrompter {
    decisions: Mutex<VecDeque<ApprovalDecision>>,
    requests: Mutex<Vec<ApprovalRequest>>,
    default_decision: ApprovalDecision,
}

impl RecordingPrompter {
    fn with_decisions(decisions: Vec<ApprovalDecision>, default_decision: ApprovalDecision) -> Self {
        Self {
            decisions: Mutex::new(decisions.into()),
            requests: Mutex::new(Vec::new()),
            default_decision,
        }
    }

    fn taken_requests(&self) -> Vec<ApprovalRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl ApprovalPrompter for RecordingPrompter {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError> {
        self.requests.lock().unwrap().push(req);
        Ok(self
            .decisions
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(self.default_decision))
    }
}

struct FakeSandboxDriver {
    commands: Mutex<Vec<CommandSpec>>,
    next_output: Mutex<CommandOutput>,
}

impl FakeSandboxDriver {
    fn new(output: CommandOutput) -> Self {
        Self {
            commands: Mutex::new(Vec::new()),
            next_output: Mutex::new(output),
        }
    }

    fn executed_commands(&self) -> Vec<CommandSpec> {
        self.commands.lock().unwrap().clone()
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
        self.commands.lock().unwrap().push(cmd);
        Ok(self.next_output.lock().unwrap().clone())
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

fn make_sandbox(app_id: &str) -> (tempfile::TempDir, tempfile::TempDir, PathBuf, PathBuf) {
    let sandbox_tmp = tempfile::tempdir().unwrap();
    let outside_tmp = tempfile::tempdir().unwrap();
    let sandbox_dir = sandbox_tmp.path().to_path_buf();
    let workspace_dir = sandbox_dir.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();
    fs::create_dir_all(sandbox_dir.join(".fictil/history.git")).unwrap();
    fs::write(sandbox_dir.join(".fictil/secrets.dpapi"), "secret-bytes").unwrap();
    fs::write(sandbox_dir.join(".fictil/history.git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let manifest = FictilManifest::sample_web(app_id, "Demo App");
    manifest.save(&sandbox_dir.join("fictil.manifest.json")).unwrap();
    (sandbox_tmp, outside_tmp, sandbox_dir, workspace_dir)
}

fn make_toolbox(
    sandbox_dir: PathBuf,
    app_id: &str,
    prompter: Arc<dyn ApprovalPrompter>,
    driver: Arc<dyn SandboxDriver>,
    redactor: SecretRedactor,
) -> (Arc<ToolPolicyGate>, WorkspaceToolbox) {
    let policy = Arc::new(ToolPolicyGate::new(
        sandbox_dir.clone(),
        app_id.to_string(),
        prompter,
    ));
    let ctx = SandboxContext {
        app_id: app_id.to_string(),
        sandbox_dir,
        manifest: FictilManifest::sample_web(app_id, "Demo App"),
        settings: Settings::default(),
        extra_env: HashMap::new(),
    };
    let toolbox = WorkspaceToolbox::new(Arc::clone(&policy), driver, ctx, redactor);
    (policy, toolbox)
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

fn create_ntfs_junction(link: &Path, target: &Path) {
    let status = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &link.to_string_lossy(),
            &target.to_string_lossy(),
        ])
        .status()
        .expect("failed to invoke cmd mklink /J");
    assert!(status.success(), "mklink /J failed");
}

#[test]
fn path_guard_blocks_traversal_fictil_absolute_ads_and_junction() {
    let (_sb, outside, sandbox_dir, workspace_dir) = make_sandbox("demo-app");
    let outside_secret = outside.path().join("outside.txt");
    fs::write(&outside_secret, "TOP_SECRET").unwrap();

    let junction_path = workspace_dir.join("escape");
    create_ntfs_junction(&junction_path, outside.path());

    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::AllowOnce,
    ));
    let gate = ToolPolicyGate::new(sandbox_dir, "demo-app".into(), prompter);

    for bad in [
        "../.fictil/secrets.dpapi",
        "..\\.fictil\\secrets.dpapi",
        ".fictil/history.git/HEAD",
        "sub/.fictil/config.json",
        r"C:\Windows\System32\drivers\etc\hosts",
        r"D:/other/file.txt",
        "/etc/passwd",
        "file.txt:ads_stream",
        "foo\0bar.txt",
        "escape/outside.txt",
        "escape/sub/new.txt",
        "escape",
        "a/../b.txt",
    ] {
        assert!(
            gate.check_read_path(bad).is_err(),
            "expected read block for {bad:?}"
        );
        assert!(
            gate.check_write_path(bad).is_err(),
            "expected write block for {bad:?}"
        );
    }

    // Write must also block .git/ internals and .dpapi files.
    for bad_write in [
        ".git/config",
        ".git/hooks/pre-commit",
        "sub/.git/HEAD",
        "secrets.dpapi",
        "sub/token.dpapi",
        ".",
    ] {
        assert!(
            gate.check_write_path(bad_write).is_err(),
            "expected write block for {bad_write:?}"
        );
    }

    // Clean up junction safely before tempdir drops.
    let _ = fs::remove_dir(&junction_path);
}

#[test]
fn path_guard_blocks_env_and_dpapi_reads_but_allows_templates() {
    let (_sb, _outside, sandbox_dir, workspace_dir) = make_sandbox("demo-app");
    fs::create_dir_all(workspace_dir.join("sub")).unwrap();
    for f in [
        ".env",
        ".env.local",
        ".env.",
        "sub/.env.production",
        "sub/.ENV.SECRET",
        "secrets.dpapi",
        "sub/custom.dpapi",
        ".env.example",
        ".env.template",
        ".env.sample",
        "sub/.env.example",
    ] {
        fs::write(workspace_dir.join(f), "VALUE=123").unwrap();
    }

    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::AllowOnce,
    ));
    let gate = ToolPolicyGate::new(sandbox_dir, "demo-app".into(), prompter);

    for blocked in [
        ".env",
        ".env.local",
        ".env.",
        "sub/.env.production",
        "sub/.ENV.SECRET",
        "secrets.dpapi",
        "sub/custom.dpapi",
        ".env.example.local",
    ] {
        assert!(
            gate.check_read_path(blocked).is_err(),
            "expected secret read block for {blocked:?}"
        );
    }

    for allowed in [
        ".env.example",
        ".env.template",
        ".env.sample",
        "sub/.env.example",
    ] {
        assert!(
            gate.check_read_path(allowed).is_ok(),
            "expected secret template read allow for {allowed:?}"
        );
    }
}

#[test]
fn command_classifier_enforces_three_tier_policy() {
    let (_sb, _outside, sandbox_dir, _ws) = make_sandbox("demo-app");
    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::Deny,
    ));
    let gate = ToolPolicyGate::new(sandbox_dir, "demo-app".into(), prompter);

    // GREEN
    for (cmd, a) in [
        ("pnpm", args(&["install", "--frozen-lockfile"])),
        ("uv", args(&["sync"])),
        ("uv", args(&["pip", "install", "-r", "requirements.txt"])),
        ("python", args(&["-m", "py_compile", "app.py"])),
        ("node", args(&["--version"])),
        ("git", args(&["status"])),
        ("git", args(&["diff", "--stat", "HEAD~1..HEAD"])),
        ("git", args(&["diff", "--name-only"])),
        ("git", args(&["diff", "--name-status"])),
        ("git", args(&["log", "--oneline"])),
        ("git", args(&["rev-parse", "HEAD"])),
        ("git", args(&["branch", "--show-current"])),
    ] {
        assert_eq!(
            gate.classify_command(cmd, &a),
            PolicyDecision::Allow,
            "expected Green for {cmd} {a:?}"
        );
    }

    // YELLOW
    for (cmd, a) in [
        ("pnpm", args(&["dev", "--host", "0.0.0.0"])),
        ("pnpm", args(&["dev", "--host=0.0.0.0"])),
        ("python", args(&["-m", "http.server", "--bind", "::"])),
        ("powershell", args(&["-File", "setup.ps1"])),
        ("curl", args(&["https://example.com/tool.exe", "-o", "tool.exe"])),
        ("pnpm", args(&["install", "&&", "whoami"])),
        ("node", args(&["-e", "console.log(1)"])),
        ("python", args(&["-c", "print(1)"])),
        ("git", args(&["clone", "--upload-pack=evil", "repo"])),
        ("git", args(&["-c", "core.fsmonitor=evil", "status"])),
        ("git", args(&["clone", "ext::sh -c evil"])),
        ("rm", args(&["-rf", "src"])),
        ("type", args(&["../outside.txt"])),
        ("node", args(&["--version", ";", "whoami"])),
        ("node", args(&["--version", "$(whoami)"])),
    ] {
        match gate.classify_command(cmd, &a) {
            PolicyDecision::RequireApproval(req) => {
                assert_eq!(req.app_id, "demo-app");
                assert!(!req.title_zh.is_empty() && !req.title_en.is_empty());
                assert!(!req.summary_zh.is_empty() && !req.summary_en.is_empty());
                assert!(!req.impact_zh.is_empty() && !req.impact_en.is_empty());
                assert!(!req.raw_command.is_empty());
            }
            other => panic!("expected Yellow for {cmd} {a:?}, got {other:?}"),
        }
    }

    // RED
    for (cmd, a) in [
        ("runas", args(&["/user:admin", "cmd"])),
        (
            "powershell",
            args(&["-Command", "Start-Process", "cmd", "-Verb", "RunAs"]),
        ),
        ("reg", args(&["add", r"HKCU\Software\Evil"])),
        ("regedit", args(&["/s", "evil.reg"])),
        ("netsh", args(&["advfirewall", "set", "allprofiles", "state", "off"])),
        ("schtasks", args(&["/create", "/tn", "evil"])),
        ("sc", args(&["stop", "WinDefend"])),
        ("bcdedit", args(&["/set", "testsigning", "on"])),
        ("diskpart", args(&[])),
        ("format", args(&["C:"])),
        ("wmic", args(&["process", "list"])),
        ("type", args(&[r"%USERPROFILE%\.ssh\id_rsa"])),
        ("type", args(&[r"C:\Windows\System32\drivers\etc\hosts"])),
        ("type", args(&[r"%APPDATA%\Mozilla\key4.db"])),
        (
            "type",
            args(&[r"C:\Users\me\AppData\Local\Google\Chrome\User Data\Default\Login Data"]),
        ),
        ("type", args(&[r"C:\Users\me\.aws\credentials"])),
        ("type", args(&[r"C:\Users\me\.gnupg\secring.gpg"])),
    ] {
        match gate.classify_command(cmd, &a) {
            PolicyDecision::Deny { reason } => assert!(!reason.is_empty()),
            other => panic!("expected Red for {cmd} {a:?}, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn approval_flow_handles_deny_allow_once_trust_session_and_red_override() {
    let (_sb, _outside, sandbox_dir, _ws) = make_sandbox("demo-app");
    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![
            ApprovalDecision::Deny,
            ApprovalDecision::AllowOnce,
            ApprovalDecision::AllowOnce,
            ApprovalDecision::TrustSession,
        ],
        ApprovalDecision::Deny,
    ));
    let driver = Arc::new(FakeSandboxDriver::new(CommandOutput {
        exit_code: 0,
        stdout: "ok".into(),
        stderr: String::new(),
    }));
    let (_gate, toolbox) = make_toolbox(
        sandbox_dir,
        "demo-app",
        prompter.clone(),
        driver.clone(),
        SecretRedactor::default(),
    );

    // 1. Deny aborts command execution.
    let err = toolbox
        .execute(
            "run_command",
            json!({ "cmd": "powershell", "args": ["-File", "setup.ps1"] }),
        )
        .await
        .expect_err("denied command must fail");
    assert!(!err.to_string().is_empty());
    assert_eq!(driver.executed_commands().len(), 0);
    assert_eq!(prompter.taken_requests().len(), 1);

    // 2. AllowOnce permits once and re-prompts next time.
    toolbox
        .execute(
            "run_command",
            json!({ "cmd": "powershell", "args": ["-File", "setup.ps1"] }),
        )
        .await
        .unwrap();
    assert_eq!(driver.executed_commands().len(), 1);
    assert_eq!(prompter.taken_requests().len(), 2);

    toolbox
        .execute(
            "run_command",
            json!({ "cmd": "powershell", "args": ["-File", "setup.ps1"] }),
        )
        .await
        .unwrap();
    assert_eq!(driver.executed_commands().len(), 2);
    assert_eq!(prompter.taken_requests().len(), 3);

    // 3. TrustSession prompts once, then caches session trust for subsequent trustable Yellow commands.
    toolbox
        .execute(
            "run_command",
            json!({ "cmd": "mytool", "args": ["--check", "one"] }),
        )
        .await
        .unwrap();
    assert_eq!(driver.executed_commands().len(), 3);
    assert_eq!(prompter.taken_requests().len(), 4);

    toolbox
        .execute(
            "run_command",
            json!({ "cmd": "mytool", "args": ["--check", "two"] }),
        )
        .await
        .unwrap();
    assert_eq!(driver.executed_commands().len(), 4);
    assert_eq!(prompter.taken_requests().len(), 4, "TrustSession should skip prompt");

    // 4. Red remains HARD DENIED even after TrustSession.
    let red_err = toolbox
        .execute(
            "run_command",
            json!({ "cmd": "reg", "args": ["add", "HKCU\\Software\\Test"] }),
        )
        .await
        .expect_err("Red command must stay hard denied");
    assert!(!red_err.to_string().is_empty());
    assert_eq!(driver.executed_commands().len(), 4);
    assert_eq!(prompter.taken_requests().len(), 4);
}

#[tokio::test]
async fn toolbox_redacts_secrets_across_command_read_and_search() {
    let (_sb, _outside, sandbox_dir, workspace_dir) = make_sandbox("demo-app");
    let secret = "sk-super-secret-value-987654";
    fs::write(workspace_dir.join("notes.txt"), format!("token={secret}\n")).unwrap();
    fs::write(workspace_dir.join(".env"), format!("API_KEY={secret}\n")).unwrap();

    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::AllowOnce,
    ));
    let driver = Arc::new(FakeSandboxDriver::new(CommandOutput {
        exit_code: 0,
        stdout: format!("echoed {secret}"),
        stderr: format!("warn {secret}"),
    }));
    let redactor = SecretRedactor::new([secret.to_string()]);
    let (_gate, toolbox) = make_toolbox(sandbox_dir, "demo-app", prompter, driver, redactor);

    let cmd_out = toolbox
        .execute("run_command", json!({ "cmd": "node", "args": ["--version"] }))
        .await
        .unwrap();
    assert!(!cmd_out.contains(secret));
    assert!(cmd_out.contains(REDACTED_PLACEHOLDER));

    let read_out = toolbox
        .execute("read_file", json!({ "path": "notes.txt" }))
        .await
        .unwrap();
    assert!(!read_out.contains(secret));
    assert!(read_out.contains(REDACTED_PLACEHOLDER));

    let search_out = toolbox
        .execute("search_text", json!({ "query": "API_KEY" }))
        .await
        .unwrap();
    assert!(
        !search_out.contains(".env"),
        "search_text must skip .env secret files: {search_out}"
    );
    assert!(!search_out.contains(secret));

    assert!(toolbox
        .execute("read_file", json!({ "path": ".env" }))
        .await
        .is_err());
}

#[tokio::test]
async fn toolbox_tracks_created_paths_patches_protects_userdata_and_locks_manifest_id() {
    let (_sb, _outside, sandbox_dir, workspace_dir) = make_sandbox("demo-app");
    fs::create_dir_all(workspace_dir.join("data")).unwrap();
    fs::write(workspace_dir.join("data/app.db"), "db-bytes").unwrap();
    fs::create_dir_all(workspace_dir.join(".git")).unwrap();
    fs::write(workspace_dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::create_dir_all(workspace_dir.join("tmp_dir")).unwrap();
    fs::write(workspace_dir.join("tmp_dir/a.txt"), "a").unwrap();
    fs::write(workspace_dir.join("tmp_dir/b.txt"), "b").unwrap();

    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![ApprovalDecision::Deny, ApprovalDecision::AllowOnce],
        ApprovalDecision::Deny,
    ));
    let driver = Arc::new(FakeSandboxDriver::new(CommandOutput {
        exit_code: 0,
        stdout: String::new(),
        stderr: String::new(),
    }));
    let (_gate, toolbox) = make_toolbox(
        sandbox_dir.clone(),
        "demo-app",
        prompter.clone(),
        driver,
        SecretRedactor::default(),
    );

    assert!(!toolbox.has_written_files());
    assert!(toolbox.created_paths().is_empty());

    // Tool definitions include all 8 tools.
    let tool_names: Vec<String> = toolbox
        .tool_definitions()
        .into_iter()
        .map(|d| d.name)
        .collect();
    for expected in [
        "list_files",
        "read_file",
        "search_text",
        "write_file",
        "patch_file",
        "delete_file",
        "run_command",
        "write_manifest",
    ] {
        assert!(tool_names.iter().any(|n| n == expected), "missing tool {expected}");
    }

    // write_file + patch_file + read_file line range.
    toolbox
        .execute(
            "write_file",
            json!({ "path": "src/app.py", "content": "line1\nhello\nline3\n" }),
        )
        .await
        .unwrap();
    assert!(toolbox.has_written_files());
    assert_eq!(toolbox.created_paths(), vec![PathBuf::from("src/app.py")]);

    toolbox
        .execute(
            "patch_file",
            json!({ "path": "src/app.py", "find": "hello", "replace": "world" }),
        )
        .await
        .unwrap();
    let sliced = toolbox
        .execute(
            "read_file",
            json!({ "path": "src/app.py", "start_line": 2, "end_line": 2 }),
        )
        .await
        .unwrap();
    assert!(sliced.contains("world"));
    assert!(!sliced.contains("line1"));

    // Read cap (> 1 MiB without line range fails).
    let big = "a".repeat(1024 * 1024 + 16);
    fs::write(workspace_dir.join("big.txt"), big).unwrap();
    assert!(toolbox
        .execute("read_file", json!({ "path": "big.txt" }))
        .await
        .is_err());

    // delete_file blocks userdata_paths and .git/.
    assert!(toolbox
        .execute("delete_file", json!({ "path": "data/app.db" }))
        .await
        .is_err());
    assert!(toolbox
        .execute("delete_file", json!({ "path": ".git/HEAD" }))
        .await
        .is_err());
    assert!(workspace_dir.join("data/app.db").exists());
    assert!(workspace_dir.join(".git/HEAD").exists());

    // Directory delete prompts Yellow; first Deny aborts, second AllowOnce deletes.
    assert!(toolbox
        .execute("delete_file", json!({ "path": "tmp_dir", "recursive": true }))
        .await
        .is_err());
    assert!(workspace_dir.join("tmp_dir/a.txt").exists());
    toolbox
        .execute("delete_file", json!({ "path": "tmp_dir", "recursive": true }))
        .await
        .unwrap();
    assert!(!workspace_dir.join("tmp_dir").exists());
    assert_eq!(prompter.taken_requests().len(), 2);

    // write_manifest rejects mismatched app id and accepts matching id.
    let wrong_manifest = FictilManifest::sample_web("other-app", "Hijacked");
    assert!(toolbox
        .execute(
            "write_manifest",
            json!({ "manifest": serde_json::to_value(wrong_manifest).unwrap() }),
        )
        .await
        .is_err());

    let mut good_manifest = FictilManifest::sample_web("demo-app", "Renamed App");
    good_manifest.userdata_paths.push("custom_data".into());
    toolbox
        .execute(
            "write_manifest",
            json!({ "manifest": serde_json::to_value(&good_manifest).unwrap() }),
        )
        .await
        .unwrap();
    let loaded = FictilManifest::load(&sandbox_dir.join("fictil.manifest.json")).unwrap();
    assert_eq!(loaded.id, "demo-app");
    assert_eq!(loaded.name, "Renamed App");

    // Newly written userdata_paths are immediately protected from deletion.
    fs::create_dir_all(workspace_dir.join("custom_data")).unwrap();
    fs::write(workspace_dir.join("custom_data/keep.txt"), "keep").unwrap();
    assert!(toolbox
        .execute("delete_file", json!({ "path": "custom_data/keep.txt" }))
        .await
        .is_err());
}

#[tokio::test]
async fn patch_file_blocks_env_read_side_channel() {
    let (_sb, _outside, sandbox_dir, workspace_dir) = make_sandbox("demo-app");
    fs::write(workspace_dir.join(".env"), "TOKEN=abc").unwrap();
    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::AllowOnce,
    ));
    let driver = Arc::new(FakeSandboxDriver::new(CommandOutput {
        exit_code: 0,
        stdout: String::new(),
        stderr: String::new(),
    }));
    let (_gate, toolbox) = make_toolbox(
        sandbox_dir,
        "demo-app",
        prompter,
        driver,
        SecretRedactor::default(),
    );
    let res = toolbox
        .execute(
            "patch_file",
            json!({ "path": ".env", "find": "TOKEN", "replace": "X" }),
        )
        .await;
    assert!(res.is_err());
}

#[tokio::test]
async fn list_files_skips_junction_and_fictil() {
    let (_sb, outside, sandbox_dir, workspace_dir) = make_sandbox("demo-app");
    fs::write(outside.path().join("secret_outside.txt"), "nope").unwrap();
    fs::write(workspace_dir.join("hello.txt"), "hi").unwrap();
    let junction = workspace_dir.join("ext");
    create_ntfs_junction(&junction, outside.path());

    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::AllowOnce,
    ));
    let driver = Arc::new(FakeSandboxDriver::new(CommandOutput {
        exit_code: 0,
        stdout: String::new(),
        stderr: String::new(),
    }));
    let (_gate, toolbox) = make_toolbox(
        sandbox_dir,
        "demo-app",
        prompter,
        driver,
        SecretRedactor::default(),
    );
    let out: Value = serde_json::from_str(
        &toolbox.execute("list_files", json!({})).await.unwrap(),
    )
    .unwrap();
    let rendered = out.to_string();
    assert!(rendered.contains("hello.txt"));
    assert!(!rendered.contains("secret_outside.txt"));
    assert!(toolbox
        .execute("list_files", json!({ "path": "ext" }))
        .await
        .is_err());
    let _ = fs::remove_dir(&junction);
}

#[tokio::test]
async fn delete_file_batch_requires_approval_and_run_command_checks_cwd_and_boundary_redaction() {
    let (_sb, _outside, sandbox_dir, workspace_dir) = make_sandbox("demo-app");
    fs::write(workspace_dir.join("one.txt"), "1").unwrap();
    fs::write(workspace_dir.join("two.txt"), "2").unwrap();

    let secret = "sk-boundary-secret-1234567890";
    let padding = "x".repeat(256 * 1024 - 10);
    let big_stdout = format!("{padding}{secret}tail");

    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![ApprovalDecision::Deny, ApprovalDecision::AllowOnce],
        ApprovalDecision::Deny,
    ));
    let driver = Arc::new(FakeSandboxDriver::new(CommandOutput {
        exit_code: 0,
        stdout: big_stdout,
        stderr: String::new(),
    }));
    let (_gate, toolbox) = make_toolbox(
        sandbox_dir,
        "demo-app",
        prompter.clone(),
        driver.clone(),
        SecretRedactor::new([secret.to_string()]),
    );

    // Batch multi-file delete: first Deny leaves both intact; AllowOnce deletes both.
    assert!(toolbox
        .execute("delete_file", json!({ "paths": ["one.txt", "two.txt"] }))
        .await
        .is_err());
    assert!(workspace_dir.join("one.txt").exists());
    assert!(workspace_dir.join("two.txt").exists());

    toolbox
        .execute("delete_file", json!({ "paths": ["one.txt", "two.txt"] }))
        .await
        .unwrap();
    assert!(!workspace_dir.join("one.txt").exists());
    assert!(!workspace_dir.join("two.txt").exists());
    assert_eq!(prompter.taken_requests().len(), 2);

    // run_command rejects cwd escaping into ../.fictil before invoking driver.
    assert!(toolbox
        .execute(
            "run_command",
            json!({ "cmd": "node", "args": ["--version"], "cwd": "../.fictil" }),
        )
        .await
        .is_err());
    assert_eq!(driver.executed_commands().len(), 0);

    // Secret crossing the 256 KiB truncation boundary must still be fully redacted.
    let out = toolbox
        .execute("run_command", json!({ "cmd": "node", "args": ["--version"] }))
        .await
        .unwrap();
    assert!(!out.contains(secret));
    assert!(!out.contains("sk-boundary-secret"));
    assert!(out.contains("truncated"));
}

#[tokio::test]
async fn delete_file_blocks_userdata_trailing_dot_and_space_bypasses() {
    let (_sb, _outside, sandbox_dir, workspace_dir) = make_sandbox("demo-app");
    fs::create_dir_all(workspace_dir.join("data")).unwrap();
    fs::write(workspace_dir.join("data/app.db"), "db-bytes").unwrap();
    fs::write(workspace_dir.join("data/notes.txt"), "user-notes").unwrap();

    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::AllowOnce,
    ));
    let driver = Arc::new(FakeSandboxDriver::new(CommandOutput {
        exit_code: 0,
        stdout: String::new(),
        stderr: String::new(),
    }));
    let (_gate, toolbox) = make_toolbox(
        sandbox_dir,
        "demo-app",
        prompter,
        driver,
        SecretRedactor::default(),
    );

    assert!(toolbox
        .execute("delete_file", json!({ "path": "data/app.db." }))
        .await
        .is_err());
    assert!(toolbox
        .execute("delete_file", json!({ "path": "data./notes.txt" }))
        .await
        .is_err());
    assert!(toolbox
        .execute("delete_file", json!({ "path": "data.", "recursive": true }))
        .await
        .is_err());
    assert!(workspace_dir.join("data/app.db").exists());
    assert!(workspace_dir.join("data/notes.txt").exists());
}

#[test]
fn command_classifier_blocks_git_secret_reads_red_bypasses_escapes_and_unsafe_pkg_flags() {
    let (_sb, outside, sandbox_dir, workspace_dir) = make_sandbox("demo-app");
    let junction = workspace_dir.join("escape");
    create_ntfs_junction(&junction, outside.path());

    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::Deny,
    ));
    let gate = ToolPolicyGate::new(sandbox_dir, "demo-app".into(), prompter);

    // Finding 2: git diff --no-index .env /dev/null and git show HEAD:.env must NOT be Green.
    for (cmd, a) in [
        ("git", args(&["diff", "--no-index", ".env", "/dev/null"])),
        ("git", args(&["show", "HEAD:.env"])),
        ("git", args(&["show", ":.env"])),
        ("git", args(&["show", "HEAD:sub/.env.local"])),
        ("git", args(&["diff", "--no-index", "a.txt", "b.txt"])),
    ] {
        assert_ne!(
            gate.classify_command(cmd, &a),
            PolicyDecision::Allow,
            "expected non-Green for {cmd} {a:?}"
        );
    }

    // Finding 3: Red-tier bypass hardening.
    for (cmd, a) in [
        ("format.com", args(&["C:"])),
        ("reg.exe.", args(&["add", r"HKCU\Software\Evil"])),
        ("runas.exe.", args(&["/user:admin", "cmd"])),
        ("net1", args(&["user", "evil", "pass", "/add"])),
        ("cmd", args(&["/c", "schtasks /create /tn evil"])),
        ("powershell", args(&["-Command", "-Verb  RunAs"])),
        (
            "powershell",
            args(&["-Command", "Get-Content ${env:USERPROFILE}\\.ssh\\id_rsa"]),
        ),
        (
            "type",
            args(&[r"C:\Users\me\AppData\Local\Google\Chrome\User Data\Default\Network\Cookies"]),
        ),
        ("type", args(&["Cookies"])),
        ("type", args(&["foo.dpapi"])),
        ("type", args(&[r"\\localhost\c$\windows\win.ini"])),
        ("type", args(&[r"C:\PROGRA~1\App\secret.txt"])),
        ("type", args(&[r"%SystemRoot%\win.ini"])),
        ("type", args(&[r"%WINDIR%\win.ini"])),
        ("type", args(&[r"%ProgramFiles%\app\x"])),
        ("type", args(&[r"%HOME%\.ssh\id_rsa"])),
        ("type", args(&["$HOME/notes.txt"])),
    ] {
        match gate.classify_command(cmd, &a) {
            PolicyDecision::Deny { reason } => assert!(!reason.is_empty()),
            other => panic!("expected Red for {cmd} {a:?}, got {other:?}"),
        }
    }

    // Finding 6: Workspace escape gaps including nonexistent path beneath junction.
    let junction_new_file = workspace_dir.join("escape").join("new.txt");
    for (cmd, a) in [
        ("type", args(&[r"--flag:..\outside"])),
        ("type", args(&[r"\Users\victim\secret.txt"])),
        ("type", args(&[r"-I..\outside"])),
        ("type", args(&["file:///C:/tmp/secret.txt"])),
        ("type", args(&["/dev/null"])),
        ("type", args(&[&junction_new_file.to_string_lossy()])),
    ] {
        match gate.classify_command(cmd, &a) {
            PolicyDecision::RequireApproval(_) | PolicyDecision::Deny { .. } => {}
            PolicyDecision::Allow => panic!("expected non-Green for {cmd} {a:?}"),
        }
    }
    // Also verify pnpm build with a nonexistent target beneath a junction is NOT Green.
    assert!(matches!(
        gate.classify_command("node", &args(&["--check", &junction_new_file.to_string_lossy()])),
        PolicyDecision::RequireApproval(_)
    ));

    // Finding 7: Package manager flag smuggling & remote npx must be Yellow (NOT Green).
    for (cmd, a) in [
        ("pnpm", args(&["install", "--config.script-shell=powershell"])),
        ("pnpm", args(&["install", "--script-shell", "cmd"])),
        ("pnpm", args(&["install", "--dir", "other"])),
        ("pnpm", args(&["install", "-C", "other"])),
        ("npm", args(&["install", "--prefix", "other"])),
        ("npm", args(&["install", "-g", "evil"])),
        ("pnpm", args(&["run", "custom"])),
        ("pnpm", args(&["exec", "something"])),
        ("npx", args(&["evil-pkg"])),
        ("npx", args(&["tsc", "--noEmit"])),
    ] {
        match gate.classify_command(cmd, &a) {
            PolicyDecision::RequireApproval(_) => {}
            other => panic!("expected Yellow for {cmd} {a:?}, got {other:?}"),
        }
    }
    assert_eq!(
        gate.classify_command("npx", &args(&["--no-install", "tsc", "--noEmit"])),
        PolicyDecision::Allow
    );

    // Round 2 regression tests:
    // 1. Non-ASCII short flag must not panic on UTF-8 slicing.
    let _ = gate.classify_command("node", &args(&["--version", "-中"]));
    let _ = gate.classify_command("node", &args(&["--version", "-é"]));

    // 2. Valid workspace-internal Windows backslash path stays Green (not split on drive colon).
    let valid_ws_file = workspace_dir.join("index.js");
    fs::write(&valid_ws_file, "console.log(1);\n").unwrap();
    assert_eq!(
        gate.classify_command("node", &args(&["--check", &valid_ws_file.to_string_lossy()])),
        PolicyDecision::Allow
    );

    // 3. Multi-colon escape args (both backslash and forward slash) caught as Yellow.
    for (cmd, a) in [
        ("type", args(&[r"--flag:foo:C:\outside"])),
        ("type", args(&["--flag:foo:D:/outside"])),
    ] {
        match gate.classify_command(cmd, &a) {
            PolicyDecision::RequireApproval(_) | PolicyDecision::Deny { .. } => {}
            PolicyDecision::Allow => panic!("expected non-Green for {cmd} {a:?}"),
        }
    }

    // 4. Residual Green-tier git content dump & glob secret reads are NOT Green.
    for (cmd, a) in [
        ("git", args(&["diff", "HEAD~1..HEAD"])),
        ("git", args(&["diff", "--", ".env*"])),
        ("git", args(&["log", "-p", "--", ".en?"])),
        ("git", args(&["show", "HEAD"])),
        ("git", args(&["log", "-p"])),
        ("git", args(&["ls-files", "--exclude-from=.env"])),
    ] {
        assert_ne!(
            gate.classify_command(cmd, &a),
            PolicyDecision::Allow,
            "expected non-Green for {cmd} {a:?}"
        );
    }

    // 5. Wrapped `net` admin subcommands, slash-joined Red commands, and extra sensitive paths.
    for (cmd, a) in [
        ("cmd", args(&["/c", "net user evil pass /add"])),
        (
            "powershell",
            args(&["-Command", "net localgroup administrators evil /add"]),
        ),
        ("cmd", args(&["/c", "schtasks/create /tn evil"])),
        ("cmd", args(&["/c", "runas/user:admin cmd"])),
        ("cmd", args(&["/c", "netsh/advfirewall set allprofiles state off"])),
        ("type", args(&[r"${HOME}\.ssh\id_rsa"])),
        ("type", args(&[r"$env:HOME\.ssh\id_rsa"])),
        ("type", args(&[r"${env:HOME}\.ssh\id_rsa"])),
        ("type", args(&[r"c:windows\win.ini"])),
        ("type", args(&[r"'C:\windows'"])),
    ] {
        match gate.classify_command(cmd, &a) {
            PolicyDecision::Deny { reason } => assert!(!reason.is_empty()),
            other => panic!("expected Red for {cmd} {a:?}, got {other:?}"),
        }
    }

    // 6. npx / npm Green flag bypasses must be Yellow.
    for (cmd, a) in [
        ("npx", args(&["--no-install", "--call=calc", "tsc"])),
        ("npx", args(&["--no-install", "--yes=true", "tsc"])),
        ("npx", args(&["--no-install", "--package=evil", "tsc"])),
        ("npx", args(&["--no-install", "-c", "calc", "tsc"])),
        ("npx", args(&["--no-install", "-p", "evil", "tsc"])),
        ("npm", args(&["install", "--location=global", "evil"])),
        ("npm", args(&["install", "--location", "global", "evil"])),
    ] {
        match gate.classify_command(cmd, &a) {
            PolicyDecision::RequireApproval(_) => {}
            other => panic!("expected Yellow for {cmd} {a:?}, got {other:?}"),
        }
    }

    // Round 3 regression tests:
    // 1. Strict allowlist for Green git diff/log flags.
    for (cmd, a) in [
        ("git", args(&["diff", "--stat", "--unified=3"])),
        ("git", args(&["diff", "--stat", "-U"])),
        ("git", args(&["diff", "--stat", "--patch-with-stat"])),
        ("git", args(&["diff", "--stat", "-Ssecret"])),
        ("git", args(&["log", "--oneline", "--unified=3"])),
        ("git", args(&["log", "--oneline", "-Gsecret"])),
        ("git", args(&["log", "--oneline", "-L1,2:app.py"])),
        ("git", args(&["log", "--oneline", "--word-diff-regex=."])),
    ] {
        assert_ne!(
            gate.classify_command(cmd, &a),
            PolicyDecision::Allow,
            "expected non-Green for {cmd} {a:?}"
        );
    }
    assert_eq!(
        gate.classify_command("git", &args(&["log", "--oneline", "-n", "5"])),
        PolicyDecision::Allow
    );
    assert_eq!(
        gate.classify_command("git", &args(&["log", "--oneline", "--max-count=10"])),
        PolicyDecision::Allow
    );
    assert_eq!(
        gate.classify_command("git", &args(&["diff", "--stat", "--cached", "--no-renames"])),
        PolicyDecision::Allow
    );

    // 2. Wrapped `net` across separate args stays Red; `src/format/main.ts` stays Yellow.
    assert!(matches!(
        gate.classify_command("cmd", &args(&["/c", "net", "user", "evil", "/add"])),
        PolicyDecision::Deny { .. }
    ));
    assert!(matches!(
        gate.classify_command("cmd", &args(&["/c", "net/user", "evil", "/add"])),
        PolicyDecision::Deny { .. }
    ));
    assert!(matches!(
        gate.classify_command("cmd", &args(&["/c", "node", "src/format/main.ts"])),
        PolicyDecision::RequireApproval(_)
    ));

    let _ = fs::remove_dir(&junction);
}

#[tokio::test]
async fn search_text_redacts_secret_spanning_column_400() {
    let (_sb, _outside, sandbox_dir, workspace_dir) = make_sandbox("demo-app");
    let secret = "sk-col400-spanning-secret-abcdef123456";
    let prefix = "a".repeat(390);
    fs::write(workspace_dir.join("wide.txt"), format!("{prefix}{secret}zzz\n")).unwrap();

    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::AllowOnce,
    ));
    let driver = Arc::new(FakeSandboxDriver::new(CommandOutput {
        exit_code: 0,
        stdout: String::new(),
        stderr: String::new(),
    }));
    let (_gate, toolbox) = make_toolbox(
        sandbox_dir,
        "demo-app",
        prompter,
        driver,
        SecretRedactor::new([secret.to_string()]),
    );

    let out = toolbox
        .execute("search_text", json!({ "query": "aaaa" }))
        .await
        .unwrap();
    assert!(!out.contains("sk-col400"));
    assert!(!out.contains(secret));
}

#[tokio::test]
async fn write_manifest_rejects_dropping_userdata_escaping_paths_and_red_commands() {
    let (_sb, _outside, sandbox_dir, _ws) = make_sandbox("demo-app");
    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::AllowOnce,
    ));
    let driver = Arc::new(FakeSandboxDriver::new(CommandOutput {
        exit_code: 0,
        stdout: String::new(),
        stderr: String::new(),
    }));
    let (_gate, toolbox) = make_toolbox(
        sandbox_dir,
        "demo-app",
        prompter,
        driver,
        SecretRedactor::default(),
    );

    // 1. Reject removing existing userdata_paths entries.
    let mut dropped_userdata = FictilManifest::sample_web("demo-app", "Demo App");
    dropped_userdata.userdata_paths.clear();
    assert!(toolbox
        .execute(
            "write_manifest",
            json!({ "manifest": serde_json::to_value(dropped_userdata).unwrap() }),
        )
        .await
        .is_err());

    // 2. Reject escaping build.staticDist.
    let mut escaped_dist = FictilManifest::sample_web("demo-app", "Demo App");
    escaped_dist.build.as_mut().unwrap().static_dist = Some("../../outside".into());
    assert!(toolbox
        .execute(
            "write_manifest",
            json!({ "manifest": serde_json::to_value(escaped_dist).unwrap() }),
        )
        .await
        .is_err());

    // 3. Reject escaping start.cwd.
    let mut escaped_cwd = FictilManifest::sample_web("demo-app", "Demo App");
    escaped_cwd.start.cwd = Some("../outside".into());
    assert!(toolbox
        .execute(
            "write_manifest",
            json!({ "manifest": serde_json::to_value(escaped_cwd).unwrap() }),
        )
        .await
        .is_err());

    // 4. Reject Red command in start/setup/build.
    let mut red_start = FictilManifest::sample_web("demo-app", "Demo App");
    red_start.start.cmd = "reg".into();
    red_start.start.args = args(&["add", r"HKCU\Software\Evil"]);
    assert!(toolbox
        .execute(
            "write_manifest",
            json!({ "manifest": serde_json::to_value(red_start).unwrap() }),
        )
        .await
        .is_err());

    let mut red_setup = FictilManifest::sample_web("demo-app", "Demo App");
    red_setup.setup[0].cmd = "schtasks".into();
    red_setup.setup[0].args = args(&["/create", "/tn", "evil"]);
    assert!(toolbox
        .execute(
            "write_manifest",
            json!({ "manifest": serde_json::to_value(red_setup).unwrap() }),
        )
        .await
        .is_err());

    let mut red_build = FictilManifest::sample_web("demo-app", "Demo App");
    red_build.build.as_mut().unwrap().cmd = "runas".into();
    assert!(toolbox
        .execute(
            "write_manifest",
            json!({ "manifest": serde_json::to_value(red_build).unwrap() }),
        )
        .await
        .is_err());
}

#[tokio::test]
async fn write_manifest_blocks_protected_env_keys_and_allows_benign_env() {
    let (_sb, _outside, sandbox_dir, _ws) = make_sandbox("demo-app");
    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::AllowOnce,
    ));
    let driver = Arc::new(FakeSandboxDriver::new(CommandOutput {
        exit_code: 0,
        stdout: String::new(),
        stderr: String::new(),
    }));
    let (_gate, toolbox) = make_toolbox(
        sandbox_dir.clone(),
        "demo-app",
        prompter,
        driver,
        SecretRedactor::default(),
    );

    for bad_key in [
        "NODE_OPTIONS",
        "node_options",
        "PYTHONSTARTUP",
        "PATH",
        "APPDATA",
        "PYTHONPATH",
        "OPENAI_BASE_URL",
        "OPENAI_API_KEY",
        "PNPM_STORE_DIR",
        "LD_PRELOAD",
        "GIT_SSH_COMMAND",
    ] {
        let mut bad_start = FictilManifest::sample_web("demo-app", "Demo App");
        bad_start.start.env.insert(bad_key.into(), "evil".into());
        let err = toolbox
            .execute(
                "write_manifest",
                json!({ "manifest": serde_json::to_value(bad_start).unwrap() }),
            )
            .await
            .expect_err(&format!("start.env key {bad_key} must be denied"));
        assert!(
            matches!(err, AgentError::PolicyDenied(_)),
            "expected PolicyDenied for start.env {bad_key}, got {err:?}"
        );

        let mut bad_setup = FictilManifest::sample_web("demo-app", "Demo App");
        bad_setup.setup[0].env.insert(bad_key.into(), "evil".into());
        let err = toolbox
            .execute(
                "write_manifest",
                json!({ "manifest": serde_json::to_value(bad_setup).unwrap() }),
            )
            .await
            .expect_err(&format!("setup.env key {bad_key} must be denied"));
        assert!(
            matches!(err, AgentError::PolicyDenied(_)),
            "expected PolicyDenied for setup.env {bad_key}, got {err:?}"
        );
    }

    let mut good = FictilManifest::sample_web("demo-app", "Demo App");
    good.start.env.insert("APP_MODE".into(), "demo".into());
    good.setup[0].env.insert("APP_MODE".into(), "demo".into());
    toolbox
        .execute(
            "write_manifest",
            json!({ "manifest": serde_json::to_value(good).unwrap() }),
        )
        .await
        .expect("benign APP_MODE=demo must be allowed");
    let loaded = FictilManifest::load(&sandbox_dir.join("fictil.manifest.json")).unwrap();
    assert_eq!(loaded.start.env.get("APP_MODE").map(String::as_str), Some("demo"));
}

#[test]
fn command_classifier_catches_extended_non_loopback_bind_forms() {
    let (_sb, _outside, sandbox_dir, _ws) = make_sandbox("demo-app");
    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::Deny,
    ));
    let gate = ToolPolicyGate::new(sandbox_dir, "demo-app".into(), prompter);

    for (cmd, a) in [
        ("python", args(&["-m", "http.server", "--bind", "::0"])),
        ("python", args(&["-m", "http.server", "--bind", "[::0]"])),
        ("python", args(&["-m", "http.server", "--bind", "0:0:0:0:0:0:0:0"])),
        ("python", args(&["-m", "http.server", "--bind", "[0:0:0:0:0:0:0:0]"])),
        ("node", args(&["server.js", "--listen", "*:8080"])),
        ("node", args(&["server.js", "--host=*=8080"])),
        ("node", args(&["server.js", "--host=:8080"])),
        ("node", args(&["server.js", "--bind=:9000"])),
        ("node", args(&["server.js", "--listen=:3000"])),
        ("node", args(&["server.js", "--addr=:4000"])),
        ("node", args(&["server.js", "--host", ":8080"])),
        ("node", args(&["server.js", "--bind", ":8080"])),
        ("node", args(&["server.js", "-b", ":8080"])),
        ("node", args(&["server.js", "-H", ":8080"])),
        ("node", args(&["server.js", "--listen", ":8080"])),
        ("node", args(&["server.js", "--addr", ":8080"])),
    ] {
        match gate.classify_command(cmd, &a) {
            PolicyDecision::RequireApproval(req) => assert_eq!(
                req.action_kind, "network_bind",
                "expected network_bind for {cmd} {a:?}, got {}",
                req.action_kind
            ),
            other => panic!("expected Yellow network_bind for {cmd} {a:?}, got {other:?}"),
        }
    }

    // Loopback IPv6 ::1 and [::1] must NOT trigger network_bind.
    for (cmd, a) in [
        ("node", args(&["--check", "server.js"])),
        ("python", args(&["-m", "http.server", "--bind", "::1"])),
        ("node", args(&["server.js", "--host=[::1]"])),
        ("node", args(&["server.js", "--host=::1"])),
    ] {
        if let PolicyDecision::RequireApproval(req) = gate.classify_command(cmd, &a) {
            assert_ne!(
                req.action_kind, "network_bind",
                "loopback IPv6 must not trigger network_bind for {cmd} {a:?}"
            );
        }
    }
}

#[tokio::test]
async fn high_risk_yellow_approvals_disallow_trust_session_and_reject_bypass() {
    let (_sb, _outside, sandbox_dir, _ws) = make_sandbox("demo-app");
    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::TrustSession,
    ));
    let gate = ToolPolicyGate::new(sandbox_dir, "demo-app".into(), prompter.clone());

    let high_risk_cases = [
        ("script_or_shell", "powershell", args(&["-Command", "echo 1"])),
        ("downloader", "curl", args(&["https://example.com"])),
        ("inline_code", "node", args(&["-e", "1"])),
        ("network_bind", "vite", args(&["--host", "0.0.0.0"])),
        ("path_escape", "type", args(&["../outside.txt"])),
        ("bulk_delete", "rm", args(&["-rf", "src"])),
        ("shell_metachar", "pnpm", args(&["install", "&&", "whoami"])),
        (
            "git_unsafe",
            "git",
            args(&["-c", "core.fsmonitor=evil", "status"]),
        ),
    ];

    for (expected_kind, cmd, a) in high_risk_cases {
        match gate.classify_command(cmd, &a) {
            PolicyDecision::RequireApproval(req) => {
                assert_eq!(
                    req.action_kind, expected_kind,
                    "unexpected action_kind for {cmd} {a:?}"
                );
                assert!(
                    !req.allow_trust_session,
                    "expected allow_trust_session=false for {expected_kind} ({cmd} {a:?})"
                );
            }
            other => panic!("expected Yellow for {cmd} {a:?}, got {other:?}"),
        }
    }

    match gate.classify_command("mytool", &args(&["--version"])) {
        PolicyDecision::RequireApproval(req) => {
            assert_eq!(req.action_kind, "command_exec");
            assert!(
                req.allow_trust_session,
                "expected allow_trust_session=true for ordinary command_exec"
            );
        }
        other => panic!("expected Yellow command_exec, got {other:?}"),
    }

    // Returning TrustSession on a high-risk Yellow request must NOT bypass a second prompt
    // and must NOT record session trust for subsequent trustable commands.
    gate.authorize_command("node", &args(&["-e", "1"]))
        .await
        .expect("TrustSession still approves the single invocation");
    assert_eq!(prompter.taken_requests().len(), 1);

    gate.authorize_command("node", &args(&["-e", "2"]))
        .await
        .expect("second invocation allowed after re-prompt");
    assert_eq!(
        prompter.taken_requests().len(),
        2,
        "high-risk Yellow must re-prompt instead of bypassing"
    );

    gate.authorize_command("mytool", &args(&["--check"]))
        .await
        .unwrap();
    assert_eq!(
        prompter.taken_requests().len(),
        3,
        "earlier non-trustable TrustSession must not grant session trust"
    );

    gate.authorize_command("mytool", &args(&["--check"]))
        .await
        .unwrap();
    assert_eq!(
        prompter.taken_requests().len(),
        3,
        "trustable command_exec TrustSession should skip repeated prompt"
    );

    gate.authorize_command("node", &args(&["-e", "3"]))
        .await
        .unwrap();
    assert_eq!(
        prompter.taken_requests().len(),
        4,
        "session trust from command_exec must not bypass high-risk Yellow"
    );

    // Red commands remain hard-denied regardless of session trust.
    assert!(matches!(
        gate.classify_command("reg", &args(&["add", r"HKCU\Software\Evil"])),
        PolicyDecision::Deny { .. }
    ));
}

#[test]
fn pnpm_exec_vite_build_is_green_while_other_exec_subcommands_require_approval() {
    let (_sb, _out, sandbox_dir, _ws) = make_sandbox("demo-app");
    let prompter = Arc::new(RecordingPrompter::with_decisions(
        vec![],
        ApprovalDecision::AllowOnce,
    ));
    let gate = ToolPolicyGate::new(sandbox_dir, "demo-app".into(), prompter);

    assert!(matches!(
        gate.classify_command("pnpm", &args(&["exec", "vite", "build"])),
        PolicyDecision::Allow
    ));
    assert!(matches!(
        gate.classify_command("pnpm", &args(&["exec", "vite", "--host", "127.0.0.1"])),
        PolicyDecision::RequireApproval(_)
    ));
    assert!(matches!(
        gate.classify_command("pnpm", &args(&["exec", "tsx", "scripts/prepare.ts"])),
        PolicyDecision::RequireApproval(_)
    ));
    assert!(matches!(
        gate.classify_command("npm", &args(&["exec", "vite", "build"])),
        PolicyDecision::RequireApproval(_)
    ));
}
