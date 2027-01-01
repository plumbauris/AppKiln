use fictil_core::{AppRecord, AppState, FictilManifest, FictilRoot, RegistryDb, SecretStore};
use fictil_ipc::IpcClient;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

struct DaemonGuard {
    child: Child,
}

impl DaemonGuard {
    fn wait_and_cleanup(mut self) {
        let _ = self.child.wait();
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn unique_pipe(tag: &str) -> String {
    format!(r"\\.\pipe\fictild-studio-ai-{tag}-{}", Uuid::new_v4())
}

fn spawn_daemon(pipe: &str, local_app_data: &Path, idle_secs: u64) -> DaemonGuard {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fictild"));
    cmd.env("LOCALAPPDATA", local_app_data)
        .args(["--pipe", pipe, "--idle-secs", &idle_secs.to_string()]);
    DaemonGuard {
        child: cmd.spawn().expect("spawn fictild"),
    }
}

async fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if !fictil_sandbox::is_pid_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    !fictil_sandbox::is_pid_alive(pid)
}

async fn shutdown_daemon(mut client: IpcClient, daemon: DaemonGuard, daemon_pid: u32) {
    let _ = client.call("shutdown", json!({})).await;
    drop(client);
    assert!(
        wait_for_pid_exit(daemon_pid, Duration::from_secs(5)).await,
        "fictild pid {daemon_pid} did not exit cleanly"
    );
    daemon.wait_and_cleanup();
}

fn seed_app(root_dir: &Path, app_id: &str, name: &str, state: AppState) -> PathBuf {
    let fictil_root = FictilRoot::new(root_dir.to_path_buf()).unwrap();
    fictil_root.ensure_layout().unwrap();
    let sandbox_dir = fictil_root.try_sandbox_dir(app_id).unwrap();
    let workspace_dir = sandbox_dir.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();
    fs::create_dir_all(sandbox_dir.join("userdata")).unwrap();
    fs::create_dir_all(sandbox_dir.join(".fictil").join("logs")).unwrap();

    let manifest: FictilManifest = serde_json::from_value(json!({
        "$schema": "https://fictil.dev/schemas/manifest-v1.json",
        "schemaVersion": 1,
        "id": app_id,
        "name": name,
        "kind": "web",
        "runtimes": {},
        "requiredSecrets": [],
        "setup": [],
        "start": {
            "cmd": "node",
            "args": ["server.js", "{{PORT}}"],
            "cwd": "."
        },
        "readiness": {
            "type": "http",
            "url": "http://127.0.0.1:{{PORT}}/",
            "timeoutSec": 15
        },
        "window": {
            "width": 960,
            "height": 640,
            "title": name
        },
        "userdataPaths": ["data"],
        "source": {
            "type": "local",
            "importedAt": "2026-12-31T00:00:00Z"
        }
    }))
    .unwrap();
    manifest
        .save(&sandbox_dir.join("fictil.manifest.json"))
        .unwrap();
    fs::write(workspace_dir.join("index.txt"), "initial\n").unwrap();

    let db = RegistryDb::open(&fictil_root.registry_path()).unwrap();
    let now = "2026-12-31T00:00:00Z".to_string();
    db.upsert_app(&AppRecord {
        id: app_id.to_string(),
        sync_id: None,
        name: name.to_string(),
        state,
        kind: manifest.kind,
        sandbox_path: sandbox_dir.clone(),
        shortcut_paths: vec![],
        installed_tag: (state == AppState::Installed).then(|| "v1".to_string()),
        created_at: now.clone(),
        updated_at: now,
    })
    .unwrap();
    sandbox_dir
}

enum MockReply {
    Text(String),
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    HoldStream,
}

async fn read_http_request_body(socket: &mut tokio::net::TcpStream) -> String {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let mut header_end = None;
    let mut content_length = 0usize;

    loop {
        let n = match socket.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        raw.extend_from_slice(&buf[..n]);
        if header_end.is_none() {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let headers = String::from_utf8_lossy(&raw[..pos]);
                for line in headers.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse::<usize>().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(end) = header_end {
            if raw.len() >= end + content_length {
                break;
            }
        }
    }
    let start = header_end.unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[start..]).into_owned()
}

async fn start_scripted_openai_server<F>(
    handler: F,
) -> (String, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>)
where
    F: Fn(usize, &Value) -> MockReply + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_srv = Arc::clone(&captured);
    let handler = Arc::new(handler);

    let task = tokio::spawn(async move {
        let mut step = 0usize;
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let current_step = step;
            step += 1;
            let captured_req = Arc::clone(&captured_srv);
            let handler_req = Arc::clone(&handler);
            tokio::spawn(async move {
                let body = read_http_request_body(&mut socket).await;
                let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                captured_req.lock().unwrap().push(parsed.clone());

                let reply = handler_req(current_step, &parsed);
                match reply {
                    MockReply::Text(text) => {
                        let chunk1 = json!({
                            "id": format!("chatcmpl-s-{current_step}"),
                            "object": "chat.completion.chunk",
                            "choices": [{
                                "index": 0,
                                "delta": { "role": "assistant", "content": text },
                                "finish_reason": Value::Null
                            }]
                        });
                        let chunk2 = json!({
                            "id": format!("chatcmpl-s-{current_step}"),
                            "object": "chat.completion.chunk",
                            "choices": [{
                                "index": 0,
                                "delta": {},
                                "finish_reason": "stop"
                            }]
                        });
                        let sse_body = format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n");
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse_body}",
                            sse_body.len()
                        );
                        let _ = socket.write_all(resp.as_bytes()).await;
                        let _ = socket.flush().await;
                    }
                    MockReply::ToolCall {
                        id,
                        name,
                        arguments,
                    } => {
                        let args_str = serde_json::to_string(&arguments).unwrap();
                        let chunk1 = json!({
                            "id": format!("chatcmpl-s-{current_step}"),
                            "object": "chat.completion.chunk",
                            "choices": [{
                                "index": 0,
                                "delta": {
                                    "role": "assistant",
                                    "tool_calls": [{
                                        "index": 0,
                                        "id": id,
                                        "type": "function",
                                        "function": {
                                            "name": name,
                                            "arguments": args_str
                                        }
                                    }]
                                },
                                "finish_reason": Value::Null
                            }]
                        });
                        let chunk2 = json!({
                            "id": format!("chatcmpl-s-{current_step}"),
                            "object": "chat.completion.chunk",
                            "choices": [{
                                "index": 0,
                                "delta": {},
                                "finish_reason": "tool_calls"
                            }]
                        });
                        let sse_body = format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n");
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse_body}",
                            sse_body.len()
                        );
                        let _ = socket.write_all(resp.as_bytes()).await;
                        let _ = socket.flush().await;
                    }
                    MockReply::HoldStream => {
                        let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n";
                        let _ = socket.write_all(headers.as_bytes()).await;
                        let chunk = json!({
                            "id": "chatcmpl-hold",
                            "object": "chat.completion.chunk",
                            "choices": [{
                                "index": 0,
                                "delta": { "role": "assistant", "content": "working..." },
                                "finish_reason": Value::Null
                            }]
                        });
                        let _ = socket
                            .write_all(format!("data: {chunk}\n\n").as_bytes())
                            .await;
                        let _ = socket.flush().await;
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                }
            });
        }
    });

    (format!("http://127.0.0.1:{port}/v1"), captured, task)
}

async fn poll_session_until<F>(
    client: &mut IpcClient,
    timeout: Duration,
    predicate: F,
) -> Value
where
    F: Fn(&Value) -> bool,
{
    let start = Instant::now();
    loop {
        let snap = client
            .call("get_studio_assistant_session", json!({}))
            .await
            .unwrap();
        if predicate(&snap) {
            return snap;
        }
        assert!(
            start.elapsed() < timeout,
            "timed out waiting for studio assistant session condition; last snapshot: {snap}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn studio_assistant_idle_snapshot_and_missing_api_key_error() {
    let tmp = tempfile::tempdir().unwrap();
    let local_app_data = tmp.path().join("LocalAppData");
    let root = tmp.path().join("Fictil");
    let pipe = unique_pipe("idle");
    let daemon = spawn_daemon(&pipe, &local_app_data, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    client
        .call("set_fictil_root", json!({ "root": root.to_string_lossy() }))
        .await
        .unwrap();

    let idle = client
        .call("get_studio_assistant_session", json!({}))
        .await
        .unwrap();
    assert_eq!(idle["status"], "idle");
    assert!(idle["focused_app_id"].is_null());
    assert_eq!(idle["messages"], json!([]));
    assert_eq!(idle["streaming_text"], "");
    assert_eq!(idle["tool_activities"], json!([]));
    assert!(idle["pending_approval"].is_null());
    assert_eq!(idle["last_snapshots"], json!([]));
    assert_eq!(idle["state_mutation_seq"], 0);
    assert!(idle["last_started_job"].is_null());
    assert!(idle["error"].is_null());

    // Empty / whitespace prompt must be rejected with invalid_params.
    let empty_err = client
        .call("send_studio_assistant_message", json!({ "prompt": "   " }))
        .await
        .unwrap_err();
    assert!(
        empty_err.to_string().contains("empty") || empty_err.to_string().contains("prompt"),
        "unexpected empty prompt error: {empty_err}"
    );

    // Non-loopback OpenAI endpoint with no DPAPI key must return clear RPC error
    // without mutating session messages or getting stuck in running.
    client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "provider": "openai_compatible",
                    "model": "gpt-4o-mini",
                    "baseUrl": "https://api.openai.com/v1"
                }
            }),
        )
        .await
        .unwrap();

    let missing_key_err = client
        .call(
            "send_studio_assistant_message",
            json!({ "prompt": "Hello studio" }),
        )
        .await
        .unwrap_err();
    let msg = missing_key_err.to_string().to_ascii_lowercase();
    assert!(
        msg.contains("api key") || msg.contains("ai provider"),
        "expected missing AI key error, got: {missing_key_err}"
    );

    let after = client
        .call("get_studio_assistant_session", json!({}))
        .await
        .unwrap();
    assert_eq!(after["status"], "idle");
    assert_eq!(after["messages"], json!([]));
    assert!(after["error"].is_null());

    let reset = client
        .call(
            "reset_studio_assistant_session",
            json!({ "focused_app_id": "demo-app" }),
        )
        .await
        .unwrap();
    assert_eq!(reset["status"], "idle");
    assert_eq!(reset["focused_app_id"], "demo-app");

    shutdown_daemon(client, daemon, daemon_pid).await;
}

#[tokio::test]
async fn studio_assistant_end_to_end_diagnostics_approval_pill_summary_and_reset() {
    let tmp = tempfile::tempdir().unwrap();
    let local_app_data = tmp.path().join("LocalAppData");
    let root = tmp.path().join("Fictil");
    let sb = seed_app(&root, "demo-app", "Demo App", AppState::Draft);
    let secret_val = "sk-super-secret-app-value-999";
    let fictil_root = FictilRoot::new(root.clone()).unwrap();
    SecretStore::set_secret(
        &fictil_root.try_app_secrets_path("demo-app").unwrap(),
        "DEMO_TOKEN",
        secret_val,
    )
    .unwrap();
    fs::write(
        sb.join(".fictil").join("logs").join("app.log"),
        format!("boot ok token={secret_val}\n"),
    )
    .unwrap();

    let (mock_url, captured_reqs, mock_task) =
        start_scripted_openai_server(|step, _body| match step {
            0 => MockReply::ToolCall {
                id: "call_diag".into(),
                name: "get_app_diagnostics".into(),
                arguments: json!({ "app_id": "demo-app", "log_lines": 20 }),
            },
            1 => MockReply::ToolCall {
                id: "call_env".into(),
                name: "get_environment_status".into(),
                arguments: json!({}),
            },
            2 => MockReply::ToolCall {
                id: "call_w1".into(),
                name: "app_write_file".into(),
                arguments: json!({
                    "app_id": "demo-app",
                    "path": "notes.txt",
                    "content": "hello studio"
                }),
            },
            3 => MockReply::ToolCall {
                id: "call_w2".into(),
                name: "app_write_file".into(),
                arguments: json!({
                    "app_id": "demo-app",
                    "path": "notes2.txt",
                    "content": "second write"
                }),
            },
            4 => MockReply::Text("已完成修复 demo-app".into()),
            5 => MockReply::ToolCall {
                id: "call_w3".into(),
                name: "app_write_file".into(),
                arguments: json!({
                    "app_id": "demo-app",
                    "path": "notes3.txt",
                    "content": "after reset"
                }),
            },
            _ => MockReply::Text("reset 后重新审批通过".into()),
        })
        .await;

    let pipe = unique_pipe("e2e");
    let daemon = spawn_daemon(&pipe, &local_app_data, 30);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    client
        .call("set_fictil_root", json!({ "root": root.to_string_lossy() }))
        .await
        .unwrap();
    client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "provider": "openai_compatible",
                    "model": "mock-model",
                    "baseUrl": mock_url
                }
            }),
        )
        .await
        .unwrap();

    let started = client
        .call(
            "send_studio_assistant_message",
            json!({
                "prompt": "Diagnose and repair demo-app",
                "focused_app_id": "demo-app",
                "attach_diagnostics": true,
                "ui_language": "zh-CN"
            }),
        )
        .await
        .unwrap();
    assert_eq!(started["focused_app_id"], "demo-app");
    assert_eq!(started["messages"].as_array().unwrap().len(), 1);

    let awaiting = poll_session_until(&mut client, Duration::from_secs(15), |s| {
        s["status"] == "awaiting_approval"
    })
    .await;
    let approval_id = awaiting["pending_approval"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(awaiting["pending_approval"]["app_id"], "demo-app");
    assert_eq!(
        awaiting["pending_approval"]["action_kind"],
        "sandbox_write_file"
    );

    // Pill summary must expose the pending studio_assistant approval.
    let summary = client.call("get_pill_summary", json!({})).await.unwrap();
    let pill_approvals = summary["pending_approvals"].as_array().unwrap();
    let studio_entry = pill_approvals
        .iter()
        .find(|e| e["source"] == "studio_assistant")
        .expect("expected studio_assistant pending approval in get_pill_summary");
    assert_eq!(studio_entry["app_id"], "demo-app");
    assert!(studio_entry["job_id"].is_null());
    assert_eq!(studio_entry["approval"]["id"], approval_id);
    assert!(summary["pending_approval_count"].as_u64().unwrap() >= 1);

    // Approve with trust_session so the second write in the same sandbox proceeds automatically.
    let approved = client
        .call(
            "respond_studio_assistant_approval",
            json!({
                "approval_id": approval_id,
                "decision": "trust_session"
            }),
        )
        .await
        .unwrap();
    assert_eq!(approved["ok"], true);

    let completed = poll_session_until(&mut client, Duration::from_secs(15), |s| {
        s["status"] == "idle" && s["messages"].as_array().unwrap().len() >= 2
    })
    .await;
    assert_eq!(
        fs::read_to_string(sb.join("workspace").join("notes.txt")).unwrap(),
        "hello studio"
    );
    assert_eq!(
        fs::read_to_string(sb.join("workspace").join("notes2.txt")).unwrap(),
        "second write"
    );
    assert!(completed["state_mutation_seq"].as_u64().unwrap() >= 1);
    assert!(
        !completed["last_snapshots"].as_array().unwrap().is_empty(),
        "expected snapshot after writes: {completed}"
    );
    assert!(
        !completed.to_string().contains(secret_val),
        "secret leaked in snapshot: {completed}"
    );

    // Verify tool results sent back to LLM redacted app secrets and omitted settings.ai.
    let reqs_str = serde_json::to_string(&*captured_reqs.lock().unwrap()).unwrap();
    assert!(
        !reqs_str.contains(secret_val),
        "secret leaked to mock LLM request!"
    );
    let step2_json = serde_json::to_string(&captured_reqs.lock().unwrap()[2]).unwrap();
    assert!(
        !step2_json.contains("activeProviderId") && !step2_json.contains("secretKeyName"),
        "settings.ai leaked in get_environment_status result: {step2_json}"
    );

    // Reset must clear messages, history, tool_activities, snapshots, and trusted_scopes.
    let reset = client
        .call("reset_studio_assistant_session", json!({}))
        .await
        .unwrap();
    assert_eq!(reset["status"], "idle");
    assert_eq!(reset["messages"], json!([]));
    assert_eq!(reset["tool_activities"], json!([]));
    assert_eq!(reset["last_snapshots"], json!([]));
    assert!(reset["focused_app_id"].is_null());

    // After reset, writing to demo-app MUST prompt for approval again.
    client
        .call(
            "send_studio_assistant_message",
            json!({ "prompt": "Write notes3.txt in demo-app" }),
        )
        .await
        .unwrap();
    let awaiting_again = poll_session_until(&mut client, Duration::from_secs(15), |s| {
        s["status"] == "awaiting_approval"
    })
    .await;
    let approval_id_2 = awaiting_again["pending_approval"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    client
        .call(
            "respond_studio_assistant_approval",
            json!({
                "approval_id": approval_id_2,
                "decision": "allow_once"
            }),
        )
        .await
        .unwrap();
    poll_session_until(&mut client, Duration::from_secs(15), |s| {
        s["status"] == "idle" && s["messages"].as_array().unwrap().len() >= 2
    })
    .await;
    assert_eq!(
        fs::read_to_string(sb.join("workspace").join("notes3.txt")).unwrap(),
        "after reset"
    );

    mock_task.abort();
    shutdown_daemon(client, daemon, daemon_pid).await;
}

#[tokio::test]
async fn studio_assistant_rejects_running_write_uninstall_trust_session_and_cancel_works() {
    let tmp = tempfile::tempdir().unwrap();
    let local_app_data = tmp.path().join("LocalAppData");
    let root = tmp.path().join("Fictil");
    let busy_sb = seed_app(&root, "busy-app", "Busy App", AppState::Installed);
    let _uninst_1 = seed_app(&root, "uninst-app-1", "Uninst 1", AppState::Draft);
    let uninst_2 = seed_app(&root, "uninst-app-2", "Uninst 2", AppState::Draft);

    let (mock_url, captured_reqs, mock_task) =
        start_scripted_openai_server(|step, _body| match step {
            0 => MockReply::ToolCall {
                id: "call_busy_write".into(),
                name: "app_write_file".into(),
                arguments: json!({
                    "app_id": "busy-app",
                    "path": "should_not_exist.txt",
                    "content": "nope"
                }),
            },
            1 => MockReply::ToolCall {
                id: "call_uninst_1".into(),
                name: "uninstall_app".into(),
                arguments: json!({ "app_id": "uninst-app-1" }),
            },
            2 => MockReply::ToolCall {
                id: "call_uninst_2".into(),
                name: "uninstall_app".into(),
                arguments: json!({ "app_id": "uninst-app-2" }),
            },
            3 => MockReply::Text("done uninstall test".into()),
            _ => MockReply::HoldStream,
        })
        .await;

    let pipe = unique_pipe("guard");
    let daemon = spawn_daemon(&pipe, &local_app_data, 30);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    client
        .call("set_fictil_root", json!({ "root": root.to_string_lossy() }))
        .await
        .unwrap();
    client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "provider": "openai_compatible",
                    "model": "mock-model",
                    "baseUrl": mock_url
                }
            }),
        )
        .await
        .unwrap();

    // Mark busy-app as running using current test PID.
    client
        .call(
            "register_running_app",
            json!({ "app_id": "busy-app", "pid": std::process::id() }),
        )
        .await
        .unwrap();

    client
        .call(
            "send_studio_assistant_message",
            json!({ "prompt": "Try busy write and uninstalls" }),
        )
        .await
        .unwrap();

    // busy-app write must be rejected WITHOUT prompting for approval, and proceed to uninstall_app.
    let awaiting_1 = poll_session_until(&mut client, Duration::from_secs(15), |s| {
        s["status"] == "awaiting_approval"
    })
    .await;
    assert!(
        !busy_sb.join("workspace").join("should_not_exist.txt").exists(),
        "write to running app must be rejected"
    );
    assert_eq!(awaiting_1["pending_approval"]["action_kind"], "uninstall_app");
    assert_eq!(awaiting_1["pending_approval"]["allow_trust_session"], false);
    assert_eq!(awaiting_1["pending_approval"]["app_id"], "uninst-app-1");

    // Verify tool activity recorded busy-app rejection as an error.
    let activities = awaiting_1["tool_activities"].as_array().unwrap();
    assert!(
        activities
            .iter()
            .any(|a| a["tool_name"] == "app_write_file" && a["is_error"] == true),
        "expected error activity for busy-app write: {activities:?}"
    );
    let step1_str = serde_json::to_string(&captured_reqs.lock().unwrap()[1])
        .unwrap()
        .to_ascii_lowercase();
    assert!(
        step1_str.contains("running"),
        "expected running conflict message in tool result: {step1_str}"
    );

    // Send trust_session for uninstall_app — must NOT grant session trust for subsequent uninstall_app!
    let approval_1_id = awaiting_1["pending_approval"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    client
        .call(
            "respond_studio_assistant_approval",
            json!({
                "approval_id": approval_1_id,
                "decision": "trust_session"
            }),
        )
        .await
        .unwrap();

    let awaiting_2 = poll_session_until(&mut client, Duration::from_secs(15), |s| {
        s["status"] == "awaiting_approval"
            && s["pending_approval"]["app_id"] == "uninst-app-2"
    })
    .await;
    assert_eq!(awaiting_2["pending_approval"]["action_kind"], "uninstall_app");
    assert_eq!(awaiting_2["pending_approval"]["allow_trust_session"], false);

    let approval_2_id = awaiting_2["pending_approval"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    client
        .call(
            "respond_studio_assistant_approval",
            json!({
                "approval_id": approval_2_id,
                "decision": "deny"
            }),
        )
        .await
        .unwrap();

    poll_session_until(&mut client, Duration::from_secs(15), |s| {
        s["status"] == "idle" && s["messages"].as_array().unwrap().len() >= 2
    })
    .await;
    assert!(uninst_2.is_dir(), "denied uninstall_app must keep sandbox");

    // Start a streaming turn that stays open and cancel it.
    client
        .call(
            "send_studio_assistant_message",
            json!({ "prompt": "Hold open for cancel test" }),
        )
        .await
        .unwrap();
    poll_session_until(&mut client, Duration::from_secs(10), |s| {
        s["status"] == "running"
    })
    .await;
    let _ = client
        .call("cancel_studio_assistant_turn", json!({}))
        .await
        .unwrap();
    let cancelled = poll_session_until(&mut client, Duration::from_secs(10), |s| {
        s["status"] == "idle"
    })
    .await;
    assert!(cancelled["pending_approval"].is_null());

    mock_task.abort();
    shutdown_daemon(client, daemon, daemon_pid).await;
}

#[tokio::test]
async fn studio_assistant_external_uninstall_cancels_and_waits_without_deadlock() {
    let tmp = tempfile::tempdir().unwrap();
    let local_app_data = tmp.path().join("LocalAppData");
    let root = tmp.path().join("Fictil");
    let target_sb = seed_app(&root, "race-app", "Race App", AppState::Draft);

    let (mock_url, _captured_reqs, mock_task) =
        start_scripted_openai_server(|_step, _body| MockReply::ToolCall {
            id: "call_race_write".into(),
            name: "app_write_file".into(),
            arguments: json!({
                "app_id": "race-app",
                "path": "pending.txt",
                "content": "should be cancelled"
            }),
        })
        .await;

    let pipe = unique_pipe("ext-uninstall");
    let daemon = spawn_daemon(&pipe, &local_app_data, 30);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    client
        .call("set_fictil_root", json!({ "root": root.to_string_lossy() }))
        .await
        .unwrap();
    client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "provider": "openai_compatible",
                    "model": "mock-model",
                    "baseUrl": mock_url
                }
            }),
        )
        .await
        .unwrap();

    client
        .call(
            "send_studio_assistant_message",
            json!({ "prompt": "Write pending.txt in race-app" }),
        )
        .await
        .unwrap();
    let awaiting = poll_session_until(&mut client, Duration::from_secs(15), |s| {
        s["status"] == "awaiting_approval"
            && s["pending_approval"]["app_id"] == "race-app"
    })
    .await;
    assert_eq!(awaiting["pending_approval"]["action_kind"], "sandbox_write_file");

    let uninst = client
        .call("uninstall_app", json!({ "app_id": "race-app" }))
        .await
        .unwrap();
    assert_eq!(uninst["ok"], true);
    assert!(!target_sb.exists(), "sandbox must be removed after external uninstall");

    let after = poll_session_until(&mut client, Duration::from_secs(5), |s| {
        s["status"] == "idle"
    })
    .await;
    assert!(after["pending_approval"].is_null());

    mock_task.abort();
    shutdown_daemon(client, daemon, daemon_pid).await;
}
