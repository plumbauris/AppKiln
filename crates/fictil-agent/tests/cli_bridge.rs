use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use fictil_agent::{
    build_provider_for_target, detect_local_cli, AgentError, ChatMessage, CliAuthStatus,
    ContentPart, LlmRequest, LlmStreamEvent, Role, StreamSink, ToolDefinition,
};
use fictil_core::{AiModelInputs, AiProviderKind, AiRetryPolicy, ResolvedAiTarget};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Writes a Node.js script and an npm-style `.cmd` wrapper shim so tests exercise
/// Fictil's real Windows `.cmd` shim unwrapping (`node.exe` + `script.js`) end-to-end.
fn create_stub_cli_cmd_shim(dir: &Path, name: &str, js_body: &str) -> PathBuf {
    let script_dir = dir.join("node_modules").join(format!("stub-{name}"));
    fs::create_dir_all(&script_dir).unwrap();
    let js_path = script_dir.join("cli.js");
    fs::write(&js_path, js_body).unwrap();

    let cmd_path = dir.join(format!("{name}.cmd"));
    let cmd_body = format!(
        "@ECHO off\r\nSETLOCAL\r\n\"node\" \"%dp0%\\node_modules\\stub-{name}\\cli.js\" %*\r\n"
    );
    fs::write(&cmd_path, cmd_body).unwrap();
    cmd_path
}

fn make_cli_target(
    protocol: AiProviderKind,
    cli_path: &Path,
    model_id: &str,
    reasoning_param: Option<&str>,
) -> ResolvedAiTarget {
    ResolvedAiTarget {
        provider_id: format!("test-{protocol:?}"),
        protocol,
        base_url: None,
        cli_path: Some(cli_path.to_string_lossy().into_owned()),
        secret_key_name: protocol.secret_key_name().into(),
        retry_policy: AiRetryPolicy::DefaultTransient,
        model_id: model_id.into(),
        context_window: None,
        max_output_tokens: None,
        inputs: AiModelInputs {
            text: true,
            image: protocol != AiProviderKind::GeminiCli,
        },
        reasoning_enabled: reasoning_param.is_some(),
        active_reasoning_level: reasoning_param.map(str::to_string),
        resolved_reasoning_param: reasoning_param.map(str::to_string),
    }
}

fn sample_tools() -> Vec<ToolDefinition> {
    vec![ToolDefinition {
        name: "read_file".into(),
        description: "Read a file inside workspace".into(),
        parameters_schema: json!({
            "type": "object",
            "properties": { "path": { "type": "string" } },
            "required": ["path"]
        }),
    }]
}

#[tokio::test]
async fn claude_cli_streams_deltas_extracts_tool_calls_and_handles_multimodal_png() {
    let tmp = tempfile::tempdir().unwrap();
    let capture_path = tmp.path().join("claude-capture.json");
    let capture_escaped = capture_path.to_string_lossy().replace('\\', "\\\\");

    let js = format!(
        r#"
const fs = require('fs');
const args = process.argv.slice(2);
let stdin = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => {{ stdin += chunk; }});
process.stdin.on('end', () => {{
  fs.writeFileSync("{capture_escaped}", JSON.stringify({{
    args,
    cwd: process.cwd(),
    stdin,
    cwdEntries: fs.readdirSync(process.cwd()),
  }}));
  const chunks = [
    "Checking manifest... ",
    "<fictil_too",
    "l_call>{{\"name\":\"read_file\",\"arguments\":{{\"path\":\"fictil.manifest.json\"}}}}</fictil_tool_call>"
  ];
  for (const text of chunks) {{
    process.stdout.write(JSON.stringify({{
      type: "stream_event",
      event: {{ type: "content_block_delta", delta: {{ type: "text_delta", text }} }}
    }}) + "\n");
  }}
  process.stdout.write(JSON.stringify({{
    type: "assistant",
    message: {{ content: [{{ type: "text", text: "DUPLICATE_SHOULD_NOT_EMIT" }}] }}
  }}) + "\n");
  process.stdout.write(JSON.stringify({{
    type: "result",
    subtype: "success",
    is_error: false,
    usage: {{ input_tokens: 120, output_tokens: 34, cache_read_input_tokens: 18 }}
  }}) + "\n");
}});
"#
    );
    let shim = create_stub_cli_cmd_shim(tmp.path(), "claude", &js);
    let target = make_cli_target(
        AiProviderKind::ClaudeCli,
        &shim,
        "claude-sonnet-4-6",
        Some("high"),
    );
    let provider = build_provider_for_target(&target, String::new(), false).unwrap();

    // 1. Text + tool calling turn
    let events: Arc<Mutex<Vec<LlmStreamEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let sink: StreamSink = {
        let events = Arc::clone(&events);
        Arc::new(move |ev| events.lock().unwrap().push(ev))
    };
    let req = LlmRequest {
        system_prompt: Some("You are Fictil onboarding engineer.".into()),
        messages: vec![ChatMessage {
            role: Role::User,
            parts: vec![ContentPart::Text("Inspect the manifest".into())],
        }],
        tools: sample_tools(),
        max_tokens: None,
        temperature: Some(0.0),
    };
    let resp = provider
        .stream_chat(req, sink, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(resp.text, "Checking manifest... ");
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].name, "read_file");
    assert_eq!(resp.tool_calls[0].arguments["path"], "fictil.manifest.json");
    assert_eq!(resp.usage.input_tokens, 120);
    assert_eq!(resp.usage.output_tokens, 34);
    assert_eq!(resp.usage.cache_read_tokens, 18);

    let captured: Value = serde_json::from_str(&fs::read_to_string(&capture_path).unwrap()).unwrap();
    let args: Vec<String> = captured["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(args.contains(&"-p".to_string()));
    assert!(args.contains(&"--strict-mcp-config".to_string()));
    assert!(args.contains(&"--no-session-persistence".to_string()));
    let tools_pos = args.iter().position(|a| a == "--tools").unwrap();
    assert_eq!(args[tools_pos + 1], "", "built-in CLI tools must be disabled with --tools \"\"");
    let model_pos = args.iter().position(|a| a == "--model").unwrap();
    assert_eq!(args[model_pos + 1], "claude-sonnet-4-6");
    let effort_pos = args.iter().position(|a| a == "--effort").unwrap();
    assert_eq!(args[effort_pos + 1], "high");
    assert_eq!(captured["cwdEntries"].as_array().unwrap().len(), 0);
    assert!(captured["stdin"]
        .as_str()
        .unwrap()
        .contains("FICTIL TOOL CALLING PROTOCOL"));

    // 2. Multimodal PNG turn switches to `--input-format stream-json`
    let png_b64 = BASE64_STANDARD.encode(b"\x89PNG\r\n\x1a\nfake-png");
    let vision_req = LlmRequest {
        system_prompt: Some("Look at the screenshot".into()),
        messages: vec![ChatMessage {
            role: Role::User,
            parts: vec![
                ContentPart::Text("Fix the button color".into()),
                ContentPart::ImagePngBase64 {
                    data: png_b64.clone(),
                },
            ],
        }],
        tools: vec![],
        max_tokens: None,
        temperature: None,
    };
    let noop: StreamSink = Arc::new(|_| {});
    provider
        .stream_chat(vision_req, noop, CancellationToken::new())
        .await
        .unwrap();

    let v_captured: Value =
        serde_json::from_str(&fs::read_to_string(&capture_path).unwrap()).unwrap();
    let v_args: Vec<String> = v_captured["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(v_args.windows(2).any(|w| w == ["--input-format", "stream-json"]));
    let stdin_json: Value = serde_json::from_str(v_captured["stdin"].as_str().unwrap().trim()).unwrap();
    assert_eq!(stdin_json["type"], "user");
    assert_eq!(stdin_json["message"]["content"][0]["type"], "image");
    assert_eq!(stdin_json["message"]["content"][0]["source"]["data"], png_b64);
    assert_eq!(stdin_json["message"]["content"][1]["type"], "text");
}

#[tokio::test]
async fn codex_cli_runs_read_only_ephemeral_attaches_temp_image_and_cleans_up() {
    let tmp = tempfile::tempdir().unwrap();
    let capture_path = tmp.path().join("codex-capture.json");
    let capture_escaped = capture_path.to_string_lossy().replace('\\', "\\\\");

    let js = format!(
        r#"
const fs = require('fs');
const args = process.argv.slice(2);
let stdin = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => {{ stdin += chunk; }});
process.stdin.on('end', () => {{
  const imgIdx = args.indexOf('--image');
  const imgPath = imgIdx >= 0 ? args[imgIdx + 1] : null;
  const imgBytesB64 = imgPath && fs.existsSync(imgPath) ? fs.readFileSync(imgPath).toString('base64') : null;
  fs.writeFileSync("{capture_escaped}", JSON.stringify({{
    args,
    cwd: process.cwd(),
    imgPath,
    imgBytesB64,
    stdin,
  }}));
  process.stdout.write(JSON.stringify({{ type: "thread.started", thread_id: "thr-1" }}) + "\n");
  process.stdout.write(JSON.stringify({{
    type: "item.completed",
    item: {{
      id: "msg-1",
      type: "agent_message",
      text: "Done! <fictil_tool_call>{{\"name\":\"read_file\",\"arguments\":{{\"path\":\"app.py\"}}}}</fictil_tool_call>"
    }}
  }}) + "\n");
  process.stdout.write(JSON.stringify({{
    type: "turn.completed",
    usage: {{ input_tokens: 88, cached_input_tokens: 20, output_tokens: 15 }}
  }}) + "\n");
}});
"#
    );
    let shim = create_stub_cli_cmd_shim(tmp.path(), "codex", &js);
    let target = make_cli_target(AiProviderKind::CodexCli, &shim, "gpt-5.4", Some("high"));
    let provider = build_provider_for_target(&target, String::new(), false).unwrap();

    let raw_png = b"\x89PNG\r\n\x1a\ncodex-test-png";
    let png_b64 = BASE64_STANDARD.encode(raw_png);
    let req = LlmRequest {
        system_prompt: Some("Codex test".into()),
        messages: vec![ChatMessage {
            role: Role::User,
            parts: vec![
                ContentPart::Text("Inspect app.py".into()),
                ContentPart::ImagePngBase64 {
                    data: png_b64.clone(),
                },
            ],
        }],
        tools: sample_tools(),
        max_tokens: None,
        temperature: None,
    };

    let noop: StreamSink = Arc::new(|_| {});
    let resp = provider
        .stream_chat(req, noop, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(resp.text, "Done! ");
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].name, "read_file");
    assert_eq!(resp.tool_calls[0].arguments["path"], "app.py");
    assert_eq!(resp.usage.input_tokens, 88);
    assert_eq!(resp.usage.cache_read_tokens, 20);
    assert_eq!(resp.usage.output_tokens, 15);

    let captured: Value = serde_json::from_str(&fs::read_to_string(&capture_path).unwrap()).unwrap();
    let args: Vec<String> = captured["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(args[0], "exec");
    assert!(args.contains(&"--json".to_string()));
    assert!(args.windows(2).any(|w| w == ["--sandbox", "read-only"]));
    assert!(args.contains(&"--ephemeral".to_string()));
    assert!(args.contains(&"--skip-git-repo-check".to_string()));
    assert!(args.windows(2).any(|w| w == ["--model", "gpt-5.4"]));
    assert!(args
        .windows(2)
        .any(|w| w == ["-c", "model_reasoning_effort=\"high\""]));
    assert_eq!(args.last().map(String::as_str), Some("-"));
    assert_eq!(captured["imgBytesB64"].as_str(), Some(png_b64.as_str()));

    // Scratch directory and staged PNG must be removed automatically after the turn.
    let staged_img = PathBuf::from(captured["imgPath"].as_str().unwrap());
    let scratch_dir = PathBuf::from(captured["cwd"].as_str().unwrap());
    assert!(!staged_img.exists(), "temp PNG should be cleaned up");
    assert!(!scratch_dir.exists(), "temp scratch dir should be cleaned up");
}

#[tokio::test]
async fn gemini_cli_isolates_tools_in_scratch_settings_streams_and_rejects_images() {
    let tmp = tempfile::tempdir().unwrap();
    let capture_path = tmp.path().join("gemini-capture.json");
    let capture_escaped = capture_path.to_string_lossy().replace('\\', "\\\\");

    let js = format!(
        r#"
const fs = require('fs');
const path = require('path');
const args = process.argv.slice(2);
let stdin = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => {{ stdin += chunk; }});
process.stdin.on('end', () => {{
  const settingsPath = path.join(process.cwd(), '.gemini', 'settings.json');
  const settings = fs.existsSync(settingsPath) ? JSON.parse(fs.readFileSync(settingsPath, 'utf8')) : null;
  fs.writeFileSync("{capture_escaped}", JSON.stringify({{ args, settings, stdin }}));
  process.stdout.write(JSON.stringify({{ type: "init", session_id: "g-1", model: "gemini-2.5-pro" }}) + "\n");
  process.stdout.write(JSON.stringify({{ type: "message", role: "assistant", content: "Hi ", delta: true }}) + "\n");
  process.stdout.write(JSON.stringify({{ type: "message", role: "assistant", content: "Gemini!", delta: true }}) + "\n");
  process.stdout.write(JSON.stringify({{ type: "result", status: "success", stats: {{ prompt_tokens: 55, response_tokens: 11, cached: 4 }} }}) + "\n");
}});
"#
    );
    let shim = create_stub_cli_cmd_shim(tmp.path(), "gemini", &js);
    let target = make_cli_target(AiProviderKind::GeminiCli, &shim, "gemini-2.5-pro", None);
    let provider = build_provider_for_target(&target, String::new(), false).unwrap();

    let req = LlmRequest {
        system_prompt: Some("Gemini test".into()),
        messages: vec![ChatMessage {
            role: Role::User,
            parts: vec![ContentPart::Text("Say hi".into())],
        }],
        tools: vec![],
        max_tokens: None,
        temperature: None,
    };
    let noop: StreamSink = Arc::new(|_| {});
    let resp = provider
        .stream_chat(req, noop.clone(), CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(resp.text, "Hi Gemini!");
    assert_eq!(resp.usage.input_tokens, 55);
    assert_eq!(resp.usage.output_tokens, 11);
    assert_eq!(resp.usage.cache_read_tokens, 4);

    let captured: Value = serde_json::from_str(&fs::read_to_string(&capture_path).unwrap()).unwrap();
    let args: Vec<String> = captured["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(args.windows(2).any(|w| w == ["--approval-mode", "plan"]));
    assert!(args.windows(2).any(|w| w == ["-m", "gemini-2.5-pro"]));
    assert_eq!(captured["settings"]["tools"]["core"], json!([]));
    assert!(captured["settings"]["tools"]["exclude"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str() == Some("run_shell_command")));

    // Image attachments must be cleanly rejected for Gemini CLI bridge.
    let img_req = LlmRequest {
        system_prompt: None,
        messages: vec![ChatMessage {
            role: Role::User,
            parts: vec![ContentPart::ImagePngBase64 {
                data: BASE64_STANDARD.encode(b"fake"),
            }],
        }],
        tools: vec![],
        max_tokens: None,
        temperature: None,
    };
    let err = provider
        .stream_chat(img_req, noop, CancellationToken::new())
        .await
        .expect_err("Gemini CLI must reject screenshot images");
    assert!(matches!(err, AgentError::InvalidConfig(_)), "got {err:?}");
}

#[tokio::test]
async fn cli_bridge_maps_auth_and_rate_limit_errors_and_cancels_promptly() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Auth error mapping
    let auth_shim = create_stub_cli_cmd_shim(
        tmp.path(),
        "claude-unauth",
        r#"process.stderr.write("Error: Not logged in. Please login first.\n"); process.exit(1);"#,
    );
    let auth_provider = build_provider_for_target(
        &make_cli_target(AiProviderKind::ClaudeCli, &auth_shim, "default", None),
        String::new(),
        false,
    )
    .unwrap();
    let base_req = || LlmRequest {
        system_prompt: None,
        messages: vec![ChatMessage {
            role: Role::User,
            parts: vec![ContentPart::Text("hi".into())],
        }],
        tools: vec![],
        max_tokens: None,
        temperature: None,
    };
    let noop: StreamSink = Arc::new(|_| {});
    let auth_err = auth_provider
        .stream_chat(base_req(), noop.clone(), CancellationToken::new())
        .await
        .unwrap_err();
    match auth_err {
        AgentError::Auth { message, .. } => {
            assert!(message.contains("claude auth login"), "message={message}");
        }
        other => panic!("expected AgentError::Auth, got {other:?}"),
    }

    // 2. Rate-limit error mapping
    let rl_shim = create_stub_cli_cmd_shim(
        tmp.path(),
        "codex-rl",
        r#"console.log(JSON.stringify({ type: "turn.failed", error: { message: "Rate limit exceeded (429)" } })); process.exit(1);"#,
    );
    let rl_provider = build_provider_for_target(
        &make_cli_target(AiProviderKind::CodexCli, &rl_shim, "default", None),
        String::new(),
        false,
    )
    .unwrap();
    let rl_err = rl_provider
        .stream_chat(base_req(), noop.clone(), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(rl_err, AgentError::RateLimited { .. }), "got {rl_err:?}");

    // 3. Cancellation terminates hanging process promptly without emitting Done
    let hang_shim = create_stub_cli_cmd_shim(
        tmp.path(),
        "claude-hang",
        r#"
process.stdout.write(JSON.stringify({
  type: "stream_event",
  event: { type: "content_block_delta", delta: { type: "text_delta", text: "partial" } }
}) + "\n");
setTimeout(() => {}, 30000);
"#,
    );
    let hang_provider = build_provider_for_target(
        &make_cli_target(AiProviderKind::ClaudeCli, &hang_shim, "default", None),
        String::new(),
        false,
    )
    .unwrap();
    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    let got_done = Arc::new(Mutex::new(false));
    let got_done_sink = Arc::clone(&got_done);
    let sink: StreamSink = Arc::new(move |ev| {
        if matches!(ev, LlmStreamEvent::TextDelta(_)) {
            cancel_trigger.cancel();
        }
        if matches!(ev, LlmStreamEvent::Done) {
            *got_done_sink.lock().unwrap() = true;
        }
    });
    let started = Instant::now();
    let cancel_err = hang_provider
        .stream_chat(base_req(), sink, cancel)
        .await
        .unwrap_err();
    assert!(matches!(cancel_err, AgentError::Cancelled), "got {cancel_err:?}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "cancellation took {:?}",
        started.elapsed()
    );
    assert!(!*got_done.lock().unwrap(), "Done must not be emitted on cancel");
}

#[tokio::test]
async fn detect_local_cli_reports_version_auth_and_suggested_models_via_custom_shim() {
    let tmp = tempfile::tempdir().unwrap();
    let claude_shim = create_stub_cli_cmd_shim(
        tmp.path(),
        "claude-probe",
        r#"
const args = process.argv.slice(2);
if (args[0] === '--version') {
  console.log('2.1.12 (Claude Code)');
  process.exit(0);
}
if (args[0] === 'auth' && args[1] === 'status') {
  console.log(JSON.stringify({ loggedIn: true, authMethod: 'claude.ai', subscriptionType: 'pro' }));
  process.exit(0);
}
process.exit(1);
"#,
    );

    let status = detect_local_cli(
        AiProviderKind::ClaudeCli,
        Some(&claude_shim.to_string_lossy()),
        false,
    )
    .await;
    assert!(status.installed);
    assert_eq!(status.version.as_deref(), Some("2.1.12 (Claude Code)"));
    assert_eq!(status.auth_status, CliAuthStatus::Authenticated);
    assert_eq!(status.auth_detail.as_deref(), Some("claude.ai (pro)"));
    assert_eq!(status.login_command, "claude auth login");
    assert!(status.suggested_models.iter().any(|m| m.id == "default"));
    assert!(status
        .suggested_models
        .iter()
        .any(|m| m.id == "claude-sonnet-4-6"));
}

/// Real-machine live end-to-end verification against an installed & signed-in local `gemini` CLI.
/// Run with:
///   cargo test --locked -p fictil-agent --test cli_bridge live_gemini_cli_e2e -- --ignored --exact --nocapture
#[tokio::test]
#[ignore = "requires locally installed & signed-in Google Gemini CLI"]
async fn live_gemini_cli_e2e() {
    let status = detect_local_cli(AiProviderKind::GeminiCli, None, true).await;
    println!("[live-gemini-cli] detect status: {status:#?}");
    assert!(
        status.installed,
        "gemini CLI not found; install via `npm install -g @google/gemini-cli`"
    );
    assert!(
        status.version.is_some(),
        "expected gemini --version to succeed"
    );
    assert!(
        status.suggested_models.len() >= 2,
        "expected dynamic/curated suggested models, got {:?}",
        status.suggested_models
    );

    let model = std::env::var("LIVE_GEMINI_CLI_MODEL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".into());
    let target = ResolvedAiTarget {
        provider_id: "live-gemini-cli".into(),
        protocol: AiProviderKind::GeminiCli,
        base_url: None,
        cli_path: None,
        secret_key_name: AiProviderKind::GeminiCli.secret_key_name().into(),
        retry_policy: AiRetryPolicy::DefaultTransient,
        model_id: model.clone(),
        context_window: None,
        max_output_tokens: None,
        inputs: AiModelInputs {
            text: true,
            image: false,
        },
        reasoning_enabled: false,
        active_reasoning_level: None,
        resolved_reasoning_param: None,
    };
    let provider = build_provider_for_target(&target, String::new(), true)
        .expect("build CliBridgeProvider for GeminiCli");

    // 1. Plain streaming chat turn
    let delta_count = Arc::new(Mutex::new(0usize));
    let dc = Arc::clone(&delta_count);
    let sink: StreamSink = Arc::new(move |ev| {
        if let LlmStreamEvent::TextDelta(_) = ev {
            *dc.lock().unwrap() += 1;
        }
    });
    let plain_req = LlmRequest {
        system_prompt: Some("You are a concise assistant. Reply with the exact word requested.".into()),
        messages: vec![ChatMessage {
            role: Role::User,
            parts: vec![ContentPart::Text("Reply with exactly: FICTIL_CLI_OK".into())],
        }],
        tools: vec![],
        max_tokens: None,
        temperature: Some(0.0),
    };
    let resp1 = provider
        .stream_chat(plain_req, sink, CancellationToken::new())
        .await
        .expect("plain Gemini CLI turn failed");
    println!(
        "[live-gemini-cli] turn 1: deltas={} text={:?} usage={:?}",
        *delta_count.lock().unwrap(),
        resp1.text,
        resp1.usage
    );
    assert!(
        resp1.text.contains("FICTIL_CLI_OK"),
        "unexpected reply: {:?}",
        resp1.text
    );

    // 2. Multi-turn `<fictil_tool_call>` protocol roundtrip (sandboxed tools via Fictil)
    let noop: StreamSink = Arc::new(|_| {});
    let tool_def = ToolDefinition {
        name: "get_fictil_code".into(),
        description: "Returns the verification code for a given key.".into(),
        parameters_schema: json!({
            "type": "object",
            "properties": { "key": { "type": "string" } },
            "required": ["key"]
        }),
    };
    let mut messages = vec![ChatMessage {
        role: Role::User,
        parts: vec![ContentPart::Text(
            "Call the tool `get_fictil_code` with {\"key\": \"alpha\"} first, then tell me the code.".into(),
        )],
    }];
    let resp2 = provider
        .stream_chat(
            LlmRequest {
                system_prompt: Some(
                    "Always call the requested Fictil tool using <fictil_tool_call> before answering."
                        .into(),
                ),
                messages: messages.clone(),
                tools: vec![tool_def.clone()],
                max_tokens: None,
                temperature: Some(0.0),
            },
            noop.clone(),
            CancellationToken::new(),
        )
        .await
        .expect("tool-call turn failed");
    println!(
        "[live-gemini-cli] turn 2 (tool request): text={:?} tool_calls={:?}",
        resp2.text, resp2.tool_calls
    );
    assert!(
        resp2.tool_calls.iter().any(|c| c.name == "get_fictil_code"),
        "expected model to emit <fictil_tool_call> for get_fictil_code, got text={:?} calls={:?}",
        resp2.text,
        resp2.tool_calls
    );
    let call = resp2
        .tool_calls
        .iter()
        .find(|c| c.name == "get_fictil_code")
        .unwrap()
        .clone();
    messages.push(ChatMessage {
        role: Role::Assistant,
        parts: vec![ContentPart::ToolCall(call.clone())],
    });
    messages.push(ChatMessage {
        role: Role::Tool,
        parts: vec![ContentPart::ToolResult(fictil_agent::ToolResult {
            call_id: call.id,
            name: call.name,
            content: r#"{"code":"CLAY-9042"}"#.into(),
            is_error: false,
        })],
    });
    let resp3 = provider
        .stream_chat(
            LlmRequest {
                system_prompt: Some(
                    "Answer concisely using the tool result without calling more tools.".into(),
                ),
                messages,
                tools: vec![tool_def],
                max_tokens: None,
                temperature: Some(0.0),
            },
            noop,
            CancellationToken::new(),
        )
        .await
        .expect("final turn after tool result failed");
    println!(
        "[live-gemini-cli] turn 3 (final): text={:?} usage={:?}",
        resp3.text, resp3.usage
    );
    assert!(
        resp3.text.contains("CLAY-9042"),
        "expected final answer to include CLAY-9042, got {:?}",
        resp3.text
    );
}
