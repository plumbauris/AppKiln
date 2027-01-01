use fictil_core::mask_secret_preview;
use fictil_ipc::IpcClient;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if !fictil_sandbox::is_pid_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    !fictil_sandbox::is_pid_alive(pid)
}

async fn poll_job(client: &mut IpcClient, job_id: &str, timeout: Duration) -> Value {
    let start = Instant::now();
    loop {
        let job = client
            .call("get_onboarding_job", json!({ "job_id": job_id }))
            .await
            .expect("get_onboarding_job failed");
        let phase = job["phase"]["phase"].as_str().unwrap_or("");
        if matches!(phase, "ready" | "failed" | "cancelled" | "unsupported") {
            return job;
        }
        assert!(
            start.elapsed() < timeout,
            "onboarding job {job_id} timed out in state: {job}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for_job_condition<F>(
    client: &mut IpcClient,
    job_id: &str,
    timeout: Duration,
    predicate: F,
) -> Value
where
    F: Fn(&Value) -> bool,
{
    let start = Instant::now();
    loop {
        let job = client
            .call("get_onboarding_job", json!({ "job_id": job_id }))
            .await
            .expect("get_onboarding_job failed");
        if predicate(&job) {
            return job;
        }
        let phase = job["phase"]["phase"].as_str().unwrap_or("");
        assert!(
            !matches!(phase, "failed" | "cancelled" | "unsupported"),
            "onboarding job {job_id} ended unexpectedly before condition met: {job}"
        );
        assert!(
            start.elapsed() < timeout,
            "onboarding job {job_id} timed out waiting for condition; last state: {job}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn spawn_daemon(pipe: &str, root: &Path, idle_secs: u64) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_fictild"))
        .args([
            "--pipe",
            pipe,
            "--fictil-root",
            &root.to_string_lossy(),
            "--idle-secs",
            &idle_secs.to_string(),
        ])
        .spawn()
        .unwrap()
}

fn write_byok_python_fixture(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    let server_py = r#"
import json
import os
import sys
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer

port = int(sys.argv[1])
byok_base = os.environ.get("OPENAI_BASE_URL", "")
byok_key = os.environ.get("OPENAI_API_KEY", "")

class Handler(BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        sys.stdout.write(f"HTTP {format % args}\n")
        sys.stdout.flush()

    def do_GET(self):
        if self.path == "/probe-byok":
            url = byok_base.rstrip("/") + "/models"
            req = urllib.request.Request(
                url,
                headers={"Authorization": f"Bearer {byok_key}"},
            )
            try:
                with urllib.request.urlopen(req, timeout=5) as resp:
                    status = resp.status
                    body = resp.read().decode("utf-8", errors="replace")
            except urllib.error.HTTPError as e:
                status = e.code
                body = e.read().decode("utf-8", errors="replace")
            payload = json.dumps({
                "status": status,
                "body": body,
            }).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return

        body = b"byok-fixture-ok"
        self.send_response(200)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

HTTPServer(("127.0.0.1", port), Handler).serve_forever()
"#;
    fs::write(dir.join("server.py"), server_py).unwrap();
    let manifest = json!({
        "$schema": "https://fictil.dev/schemas/manifest-v1.json",
        "schemaVersion": 1,
        "id": "byok-guard-placeholder",
        "name": "BYOK Guard Fixture",
        "kind": "web",
        "runtimes": {},
        "requiredSecrets": [
            {
                "env": "OPENAI_API_KEY",
                "label": "OpenAI API Key",
                "optional": false,
                "supportsByokProxy": true
            }
        ],
        "setup": [],
        "start": {
            "cmd": "python",
            "args": ["-u", "server.py", "{{PORT}}"],
            "cwd": "."
        },
        "readiness": {
            "type": "http",
            "url": "http://127.0.0.1:{{PORT}}/",
            "timeoutSec": 20
        },
        "window": {
            "width": 960,
            "height": 640,
            "title": "BYOK Guard Fixture"
        },
        "userdataPaths": ["data"],
        "source": {
            "type": "local",
            "importedAt": "2027-01-01T00:00:00Z"
        }
    });
    fs::write(
        dir.join("fictil.manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
}

async fn spawn_mock_models_server(
    response_body: &'static str,
) -> (
    String,
    Arc<Mutex<Vec<(String, String)>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen_headers = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_headers);

    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let seen = Arc::clone(&seen_clone);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let raw = String::from_utf8_lossy(&buf[..n]);
                {
                    let mut captured = seen.lock().unwrap();
                    for line in raw.lines().skip(1) {
                        if line.trim().is_empty() {
                            break;
                        }
                        if let Some((name, value)) = line.split_once(':') {
                            captured.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
                        }
                    }
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                    response_body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    (format!("http://127.0.0.1:{port}"), seen_headers, task)
}

#[tokio::test]
async fn list_secret_hints_returns_masked_hints_without_plaintext() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pipe = format!(r"\\.\pipe\fictild-ai-hints-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    let empty = client.call("list_secret_hints", json!({})).await.unwrap();
    assert_eq!(empty["hints"], json!({}));

    let long_secret = "sk-live-secret-abcdef1234567890";
    let short_secret = "shortkey";
    client
        .call(
            "set_secret",
            json!({ "key": "OPENAI_API_KEY", "value": long_secret }),
        )
        .await
        .unwrap();
    client
        .call(
            "set_secret",
            json!({ "key": "AI_PROVIDER_KEY_SHORT", "value": short_secret }),
        )
        .await
        .unwrap();

    let res = client.call("list_secret_hints", json!({})).await.unwrap();
    let hints = res["hints"].as_object().expect("hints object");
    assert_eq!(hints.len(), 2);
    assert_eq!(
        hints["OPENAI_API_KEY"].as_str(),
        Some(mask_secret_preview(long_secret).as_str())
    );
    assert_eq!(
        hints["AI_PROVIDER_KEY_SHORT"].as_str(),
        Some(mask_secret_preview(short_secret).as_str())
    );

    let serialized = res.to_string();
    assert!(
        !serialized.contains(long_secret),
        "plaintext long secret leaked: {serialized}"
    );
    assert!(
        !serialized.contains(short_secret),
        "plaintext short secret leaked: {serialized}"
    );

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn delete_secret_enforces_allowlist_and_active_reference_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pipe = format!(r"\\.\pipe\fictild-ai-del-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    for (key, val) in [
        ("OPENAI_API_KEY", "sk-openai-keep-123456"),
        ("ANTHROPIC_API_KEY", "sk-ant-keep-123456"),
        ("GEMINI_API_KEY", "gem-keep-1234567890"),
        ("CUSTOM_OTHER_KEY", "other-keep-123456"),
        ("AI_PROVIDER_KEY_USED", "sk-used-1234567890"),
        ("AI_PROVIDER_KEY_UNUSED", "sk-unused-1234567890"),
    ] {
        client
            .call("set_secret", json!({ "key": key, "value": val }))
            .await
            .unwrap();
    }

    // Save a custom provider referencing AI_PROVIDER_KEY_USED.
    let current = client.call("get_settings", json!({})).await.unwrap();
    let mut providers = current["ai"]["providers"].as_array().unwrap().clone();
    providers.push(json!({
        "id": "custom-used",
        "displayName": "Custom Used",
        "protocol": "openai_compatible",
        "baseUrl": "http://127.0.0.1:9999/v1",
        "secretKeyName": "AI_PROVIDER_KEY_USED",
        "retryPolicy": "default_transient",
        "models": [
            {
                "id": "custom-model",
                "displayName": "Custom Model"
            }
        ]
    }));
    client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "providers": providers,
                    "activeProviderId": "openai",
                    "activeModelId": "gpt-4o-mini"
                }
            }),
        )
        .await
        .unwrap();

    // Non-AI_PROVIDER_KEY_* and legacy built-in keys must be rejected.
    for blocked in [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "CUSTOM_OTHER_KEY",
        "AI_PROVIDER_KEY_",
    ] {
        let err = client
            .call("delete_secret", json!({ "key": blocked }))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("invalid") || err.to_string().contains("not eligible"),
            "expected invalid params error for {blocked}, got: {err}"
        );
    }

    // Active referenced custom key must be refused even though it matches AI_PROVIDER_KEY_*.
    let ref_err = client
        .call("delete_secret", json!({ "key": "AI_PROVIDER_KEY_USED" }))
        .await
        .unwrap_err();
    assert!(
        ref_err.to_string().contains("referenced"),
        "expected referenced guard error, got: {ref_err}"
    );

    // Unused AI_PROVIDER_KEY_* succeeds cleanly.
    let deleted = client
        .call("delete_secret", json!({ "key": "AI_PROVIDER_KEY_UNUSED" }))
        .await
        .unwrap();
    assert_eq!(deleted["ok"], true);
    assert_eq!(deleted["key"], "AI_PROVIDER_KEY_UNUSED");

    let keys_after = client.call("list_secret_keys", json!({})).await.unwrap();
    let keys: Vec<&str> = keys_after["keys"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(!keys.contains(&"AI_PROVIDER_KEY_UNUSED"));
    assert!(keys.contains(&"AI_PROVIDER_KEY_USED"));
    assert!(keys.contains(&"OPENAI_API_KEY"));

    let hints_after = client.call("list_secret_hints", json!({})).await.unwrap();
    assert!(hints_after["hints"].get("AI_PROVIDER_KEY_UNUSED").is_none());
    assert!(hints_after["hints"].get("AI_PROVIDER_KEY_USED").is_some());

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn update_settings_supports_legacy_flat_patch_and_protects_running_byok_on_anthropic_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let fixture = tmp.path().join("byok-guard-py");
    write_byok_python_fixture(&fixture);

    let (mock_origin_1, seen_1, mock_task_1) =
        spawn_mock_models_server(r#"{"object":"list","data":[{"id":"m1"}]}"#).await;
    let (mock_origin_2, seen_2, mock_task_2) =
        spawn_mock_models_server(r#"{"object":"list","data":[{"id":"m2"}]}"#).await;
    let mock_url_1 = format!("{mock_origin_1}/v1");
    let mock_url_2 = format!("{mock_origin_2}/v1");

    let pipe = format!(r"\\.\pipe\fictild-ai-byok-guard-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 30);

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    let gateway_port = status["gateway_port"].as_u64().unwrap() as u16;

    // Seed an openai provider and a custom provider so we can verify legacy flat patches preserve providers[].
    let initial = client.call("get_settings", json!({})).await.unwrap();
    let mut providers = initial["ai"]["providers"].as_array().unwrap().clone();
    providers.push(json!({
        "id": "openai",
        "displayName": "OpenAI",
        "protocol": "openai_compatible",
        "baseUrl": null,
        "secretKeyName": "OPENAI_API_KEY",
        "retryPolicy": "default_transient",
        "templateId": "openai",
        "models": [
            {
                "id": "gpt-4o-mini",
                "displayName": "GPT-4o mini"
            }
        ]
    }));
    providers.push(json!({
        "id": "my-custom-provider",
        "displayName": "My Custom",
        "protocol": "openai_compatible",
        "baseUrl": "http://127.0.0.1:8123/v1",
        "secretKeyName": "AI_PROVIDER_KEY_MY_CUSTOM",
        "retryPolicy": "default_transient",
        "models": [
            {
                "id": "custom-fast",
                "displayName": "Custom Fast"
            }
        ]
    }));
    client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "providers": providers,
                    "activeProviderId": "openai",
                    "activeModelId": "gpt-4o-mini"
                }
            }),
        )
        .await
        .unwrap();

    // Legacy flat patch updates openai target while keeping custom provider intact.
    let updated_legacy = client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "provider": "openai_compatible",
                    "model": "gpt-4o-mini",
                    "baseUrl": mock_url_1
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(updated_legacy["ai"]["activeProviderId"], "openai");
    assert_eq!(updated_legacy["ai"]["baseUrl"], mock_url_1);
    assert!(
        updated_legacy["ai"]["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "my-custom-provider"),
        "legacy flat patch dropped custom provider: {updated_legacy}"
    );

    client
        .call(
            "set_secret",
            json!({ "key": "OPENAI_API_KEY", "value": "sk-key-one-111111" }),
        )
        .await
        .unwrap();

    let imported = client
        .call(
            "import_source",
            json!({
                "source_type": "local_dir",
                "path": fixture.to_string_lossy(),
                "name": "BYOK Guard Fixture"
            }),
        )
        .await
        .unwrap();
    let job_id = imported["job_id"].as_str().unwrap().to_string();
    let app_id = imported["app_id"].as_str().unwrap().to_string();

    wait_for_job_condition(&mut client, &job_id, Duration::from_secs(15), |j| {
        j["phase"]["phase"] == "awaiting_secrets"
    })
    .await;
    client
        .call(
            "submit_app_secrets",
            json!({
                "app_id": app_id,
                "job_id": job_id,
                "secrets": {},
                "enable_byok_proxy": true
            }),
        )
        .await
        .unwrap();
    let waiting_approval =
        wait_for_job_condition(&mut client, &job_id, Duration::from_secs(15), |j| {
            j["pending_approval"].is_object()
        })
        .await;
    let approval_id = waiting_approval["pending_approval"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    client
        .call(
            "respond_approval",
            json!({
                "job_id": job_id,
                "approval_id": approval_id,
                "decision": "allow_once"
            }),
        )
        .await
        .unwrap();
    let ready = poll_job(&mut client, &job_id, Duration::from_secs(20)).await;
    assert_eq!(ready["phase"]["phase"], "ready", "job failed: {ready}");

    let http = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{gateway_port}")).unwrap())
        .build()
        .unwrap();
    let origin = format!("http://{app_id}.fictil.local/probe-byok");
    let p1: Value = http.get(&origin).send().await.unwrap().json().await.unwrap();
    assert_eq!(p1["status"], 200, "initial BYOK probe failed: {p1}");
    assert!(seen_1
        .lock()
        .unwrap()
        .iter()
        .any(|(k, v)| k == "authorization" && v == "Bearer sk-key-one-111111"));

    // Legacy flat switch to Anthropic keeps providers[], flips byok_supported=false,
    // AND leaves the live OpenAI-compatible BYOK upstream returning 200 (not 501).
    let switched_ant = client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "provider": "anthropic",
                    "model": "claude-sonnet-4-5",
                    "baseUrl": null
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(switched_ant["ai"]["activeProviderId"], "anthropic");
    assert!(switched_ant["ai"]["providers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["id"] == "my-custom-provider"));

    let sec_status_ant = client
        .call("get_app_secret_status", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(sec_status_ant["byok_supported"], false);

    let p2: Value = http.get(&origin).send().await.unwrap().json().await.unwrap();
    assert_eq!(
        p2["status"], 200,
        "switching to Anthropic must not break live BYOK upstream: {p2}"
    );

    // Switching back to OpenAI-compatible with mock_url_2 updates the live BYOK upstream.
    client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "provider": "openai_compatible",
                    "model": "gpt-4o-mini",
                    "baseUrl": mock_url_2
                }
            }),
        )
        .await
        .unwrap();
    let p3: Value = http.get(&origin).send().await.unwrap().json().await.unwrap();
    assert_eq!(p3["status"], 200, "resynced BYOK probe failed: {p3}");
    assert!(seen_2
        .lock()
        .unwrap()
        .iter()
        .any(|(k, v)| k == "authorization" && v == "Bearer sk-key-one-111111"));

    // Clearing providers[] flips byok_supported=false and prevents set_secret from
    // syncing live BYOK upstreams with a phantom default OpenAI config.
    let cleared = client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "providers": [],
                    "activeProviderId": "",
                    "activeModelId": ""
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(cleared["ai"]["providers"], json!([]));

    let sec_status_empty = client
        .call("get_app_secret_status", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(sec_status_empty["byok_supported"], false);

    seen_2.lock().unwrap().clear();
    client
        .call(
            "set_secret",
            json!({ "key": "OPENAI_API_KEY", "value": "sk-phantom-should-not-sync" }),
        )
        .await
        .unwrap();
    let p4: Value = http.get(&origin).send().await.unwrap().json().await.unwrap();
    assert_eq!(
        p4["status"], 200,
        "set_secret with empty providers must not overwrite live BYOK upstream: {p4}"
    );
    let captured_after_empty = seen_2.lock().unwrap().clone();
    assert!(
        captured_after_empty
            .iter()
            .any(|(k, v)| k == "authorization" && v == "Bearer sk-key-one-111111"),
        "expected existing BYOK key to remain active, got: {captured_after_empty:?}"
    );
    assert!(
        !captured_after_empty
            .iter()
            .any(|(_, v)| v.contains("sk-phantom-should-not-sync")),
        "phantom secret leaked into BYOK upstream sync: {captured_after_empty:?}"
    );

    client
        .call("delete_app", json!({ "app_id": app_id }))
        .await
        .unwrap();
    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
    mock_task_1.abort();
    mock_task_2.abort();
}

#[tokio::test]
async fn fetch_provider_models_uses_override_key_or_saved_secret_against_mock_server() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let (openai_origin, openai_headers, openai_task) = spawn_mock_models_server(
        r#"{"object":"list","data":[{"id":"gpt-4o-mini","display_name":"GPT-4o Mini"},{"id":"custom-r1"}]}"#,
    )
    .await;
    let (anthropic_origin, anthropic_headers, anthropic_task) = spawn_mock_models_server(
        r#"{"data":[{"id":"claude-sonnet-4-5","display_name":"Claude Sonnet 4.5"}]}"#,
    )
    .await;

    let pipe = format!(r"\\.\pipe\fictild-ai-fetch-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    // 1. Unsaved override key must be used directly without persisting to DPAPI.
    let override_key = "sk-override-ephemeral-999999";
    let fetched_override = client
        .call(
            "fetch_provider_models",
            json!({
                "protocol": "openai_compatible",
                "base_url": format!("{openai_origin}/v1"),
                "api_key_override": override_key
            }),
        )
        .await
        .unwrap();
    let models = fetched_override["models"].as_array().expect("models array");
    assert_eq!(models.len(), 2);
    assert_eq!(models[0]["id"], "custom-r1");
    assert_eq!(models[1]["id"], "gpt-4o-mini");
    assert_eq!(models[1]["displayName"], "GPT-4o Mini");
    assert!(openai_headers
        .lock()
        .unwrap()
        .iter()
        .any(|(k, v)| k == "authorization" && v == &format!("Bearer {override_key}")));
    let keys_after_override = client.call("list_secret_keys", json!({})).await.unwrap();
    assert!(keys_after_override["keys"].as_array().unwrap().is_empty());

    // 2. Saved custom secret_key_name (with camelCase aliases supported too).
    let custom_key = "sk-saved-custom-777777";
    client
        .call(
            "set_secret",
            json!({ "key": "AI_PROVIDER_KEY_FETCH_1", "value": custom_key }),
        )
        .await
        .unwrap();
    openai_headers.lock().unwrap().clear();
    let fetched_saved = client
        .call(
            "fetch_provider_models",
            json!({
                "protocol": "openai_compatible",
                "baseUrl": format!("{openai_origin}/v1"),
                "secretKeyName": "AI_PROVIDER_KEY_FETCH_1"
            }),
        )
        .await
        .unwrap();
    assert_eq!(fetched_saved["models"].as_array().unwrap().len(), 2);
    assert!(openai_headers
        .lock()
        .unwrap()
        .iter()
        .any(|(k, v)| k == "authorization" && v == &format!("Bearer {custom_key}")));

    // 3. Default protocol secret key fallback (Anthropic).
    let anthropic_key = "sk-ant-default-555555";
    client
        .call(
            "set_secret",
            json!({ "key": "ANTHROPIC_API_KEY", "value": anthropic_key }),
        )
        .await
        .unwrap();
    let fetched_ant = client
        .call(
            "fetch_provider_models",
            json!({
                "protocol": "anthropic",
                "base_url": anthropic_origin
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        fetched_ant["models"],
        json!([{ "id": "claude-sonnet-4-5", "displayName": "Claude Sonnet 4.5" }])
    );
    assert!(anthropic_headers
        .lock()
        .unwrap()
        .iter()
        .any(|(k, v)| k == "x-api-key" && v == anthropic_key));

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
    openai_task.abort();
    anthropic_task.abort();
}

#[tokio::test]
async fn send_companion_message_rejects_screenshot_when_active_model_disables_image_input() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pipe = format!(r"\\.\pipe\fictild-ai-vision-guard-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    let current = client.call("get_settings", json!({})).await.unwrap();
    let mut providers = current["ai"]["providers"].as_array().unwrap().clone();
    providers.push(json!({
        "id": "text-only-provider",
        "displayName": "Text Only Provider",
        "protocol": "openai_compatible",
        "baseUrl": "http://127.0.0.1:9999/v1",
        "secretKeyName": "AI_PROVIDER_KEY_TEXT_ONLY",
        "retryPolicy": "default_transient",
        "models": [
            {
                "id": "text-only-model",
                "displayName": "Text Only Model",
                "inputs": { "image": false }
            }
        ]
    }));
    client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "providers": providers,
                    "activeProviderId": "text-only-provider",
                    "activeModelId": "text-only-model"
                }
            }),
        )
        .await
        .unwrap();

    let err = client
        .call(
            "send_companion_message",
            json!({
                "app_id": "demo-app",
                "prompt": "Inspect this screenshot",
                "screenshot_png_base64": "iVBORw0KGgo="
            }),
        )
        .await
        .unwrap_err();
    match err {
        fictil_ipc::IpcError::Rpc(rpc) => {
            assert_eq!(rpc.code, fictil_ipc::protocol::INVALID_REQUEST_CODE);
            assert!(
                rpc.message.contains("image input"),
                "expected image input rejection message, got: {}",
                rpc.message
            );
        }
        other => panic!("expected Rpc invalid_request error, got: {other:?}"),
    }

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn local_cli_detection_model_fetch_settings_and_byok_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pipe = format!(r"\\.\pipe\fictild-local-cli-rpc-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);

    // Stage a stub Claude CLI `.cmd` shim backed by Node.
    let stub_dir = tmp.path().join("stub-cli");
    let mod_dir = stub_dir.join("node_modules").join("stub-claude");
    fs::create_dir_all(&mod_dir).unwrap();
    fs::write(
        mod_dir.join("cli.js"),
        r#"
const args = process.argv.slice(2);
if (args[0] === '--version') {
  console.log('2.1.99 (Stub Claude Code)');
  process.exit(0);
}
if (args[0] === 'auth' && args[1] === 'status') {
  console.log(JSON.stringify({ loggedIn: true, authMethod: 'claude.ai', subscriptionType: 'max' }));
  process.exit(0);
}
process.exit(0);
"#,
    )
    .unwrap();
    let stub_cmd = stub_dir.join("claude.cmd");
    fs::write(
        &stub_cmd,
        "@ECHO off\r\nSETLOCAL\r\n\"node\" \"%dp0%\\node_modules\\stub-claude\\cli.js\" %*\r\n",
    )
    .unwrap();

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    // 1. detect_local_clis returns all 3 CLIs and honors customPaths override.
    let detected = client
        .call(
            "detect_local_clis",
            json!({
                "customPaths": {
                    "claude_cli": stub_cmd.to_string_lossy()
                }
            }),
        )
        .await
        .unwrap();
    let clis = detected["clis"].as_array().unwrap();
    assert_eq!(clis.len(), 3);
    let claude = clis
        .iter()
        .find(|c| c["protocol"] == "claude_cli")
        .expect("claude_cli status present");
    assert_eq!(claude["installed"], true);
    assert_eq!(claude["version"], "2.1.99 (Stub Claude Code)");
    assert_eq!(claude["authStatus"], "authenticated");
    assert_eq!(claude["authDetail"], "claude.ai (max)");

    // 2. fetch_provider_models works for claude_cli with cliPath and needs no API key.
    let fetched = client
        .call(
            "fetch_provider_models",
            json!({
                "protocol": "claude_cli",
                "cliPath": stub_cmd.to_string_lossy()
            }),
        )
        .await
        .unwrap();
    let models = fetched["models"].as_array().unwrap();
    assert!(models.iter().any(|m| m["id"] == "default"));
    assert!(models.iter().any(|m| m["id"] == "claude-sonnet-4-6"));

    // 3. Persist claude_cli with cliPath in settings.json and verify roundtrip + BYOK Ruling #1.
    let saved = client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "providers": [
                        {
                            "id": "claude-cli",
                            "displayName": "Claude Code CLI",
                            "protocol": "claude_cli",
                            "baseUrl": null,
                            "cliPath": stub_cmd.to_string_lossy(),
                            "secretKeyName": "CLAUDE_CLI_AUTH",
                            "retryPolicy": "default_transient",
                            "templateId": "claude-cli",
                            "models": [
                                {
                                    "id": "default",
                                    "displayName": "CLI Default",
                                    "inputs": { "text": true, "image": true }
                                }
                            ]
                        }
                    ],
                    "activeProviderId": "claude-cli",
                    "activeModelId": "default"
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(saved["ai"]["provider"], "claude_cli");
    assert_eq!(
        saved["ai"]["providers"][0]["cliPath"].as_str(),
        Some(stub_cmd.to_string_lossy().as_ref())
    );

    // Import a BYOK fixture app and verify get_app_secret_status reports byok_supported == false
    // while active provider is a local CLI bridge (Design Ruling #1).
    let app_src = tmp.path().join("byok-cli-app");
    write_byok_python_fixture(&app_src);
    let imp = client
        .call(
            "import_source",
            json!({
                "source_type": "local_dir",
                "path": app_src.to_string_lossy()
            }),
        )
        .await
        .unwrap();
    let app_id = imp["app_id"].as_str().unwrap().to_string();
    let job_id = imp["job_id"].as_str().unwrap().to_string();
    let secret_status = client
        .call("get_app_secret_status", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(
        secret_status["byok_supported"], false,
        "local CLI provider must not advertise OpenAI BYOK proxy support"
    );
    let _ = client
        .call("cancel_onboarding", json!({ "job_id": job_id }))
        .await;

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}
