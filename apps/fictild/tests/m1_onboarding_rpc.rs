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

fn write_static_python_fixture(dir: &Path, body: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("index.html"), body).unwrap();
    let manifest = json!({
        "$schema": "https://fictil.dev/schemas/manifest-v1.json",
        "schemaVersion": 1,
        "id": "fixture-placeholder",
        "name": "Static Fixture",
        "kind": "web",
        "runtimes": {},
        "requiredSecrets": [],
        "setup": [],
        "start": {
            "cmd": "python",
            "args": ["-m", "http.server", "{{PORT}}", "--bind", "127.0.0.1"],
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
            "title": "Static Fixture"
        },
        "userdataPaths": ["data"],
        "source": {
            "type": "local",
            "importedAt": "2026-12-30T00:00:00Z"
        }
    });
    fs::write(
        dir.join("fictil.manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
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
secret_val = os.environ.get("MY_APP_SECRET", "")
byok_base = os.environ.get("OPENAI_BASE_URL", "")
byok_key = os.environ.get("OPENAI_API_KEY", "")

print(f"BOOT_SECRETS app={secret_val} byok={byok_key}", flush=True)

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
                "has_app_secret": bool(secret_val),
                "byok_key_prefix": byok_key[:11],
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
        "id": "byok-placeholder",
        "name": "BYOK Fixture",
        "kind": "web",
        "runtimes": {},
        "requiredSecrets": [
            {
                "env": "MY_APP_SECRET",
                "label": "My App Secret",
                "optional": false,
                "supportsByokProxy": false
            },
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
            "title": "BYOK Fixture"
        },
        "userdataPaths": ["data"],
        "source": {
            "type": "local",
            "importedAt": "2026-12-30T00:00:00Z"
        }
    });
    fs::write(
        dir.join("fictil.manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
}

async fn spawn_mock_openai_server() -> (String, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>)
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen_auth = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_auth);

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
                for line in raw.lines() {
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("authorization") {
                            seen.lock().unwrap().push(value.trim().to_string());
                        }
                    }
                }
                let body = r#"{"object":"list","data":[]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    (format!("http://127.0.0.1:{port}/v1"), seen_auth, task)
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

#[tokio::test]
async fn list_templates_returns_builtin_web_and_python_gui_templates() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pipe = format!(r"\\.\pipe\fictild-m1-tpl-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let res = client.call("list_templates", json!({})).await.unwrap();
    let ids: Vec<&str> = res["templates"]
        .as_array()
        .expect("templates array")
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert!(ids.contains(&"blank-web-vite"), "got templates: {ids:?}");
    assert!(ids.contains(&"blank-python-gui"), "got templates: {ids:?}");

    client.call("shutdown", json!({})).await.unwrap();
    let daemon_pid = daemon.id();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn import_source_serves_via_gateway_keeps_daemon_alive_then_stops_and_deletes_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let fixture = tmp.path().join("static-py");
    write_static_python_fixture(&fixture, "<h1>fictil-m1-live</h1>");

    let pipe = format!(r"\\.\pipe\fictild-m1-import-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 1);

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    let gateway_port = status["gateway_port"].as_u64().unwrap() as u16;

    // Import local runnable Python HTTP fixture asynchronously.
    let imported = client
        .call(
            "import_source",
            json!({
                "source_type": "local_dir",
                "path": fixture.to_string_lossy(),
                "name": "Live Static Fixture"
            }),
        )
        .await
        .unwrap();
    let job_id = imported["job_id"].as_str().unwrap().to_string();
    let app_id = imported["app_id"].as_str().unwrap().to_string();

    let job = poll_job(&mut client, &job_id, Duration::from_secs(30)).await;
    assert_eq!(job["phase"]["phase"], "ready", "job failed: {job}");
    let expected_origin = format!("http://{app_id}.fictil.local/");
    assert_eq!(job["origin"].as_str(), Some(expected_origin.as_str()));

    // App must be registered as Draft in list_apps.
    let apps = client.call("list_apps", json!({})).await.unwrap();
    let entry = apps["apps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"].as_str() == Some(app_id.as_str()))
        .expect("imported app missing from list_apps");
    assert_eq!(entry["state"], "draft");
    assert_eq!(entry["kind"], "web");

    // Live HTTP must be served at http://<app_id>.fictil.local/ via fictil-gateway.
    let http = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{gateway_port}")).unwrap())
        .build()
        .unwrap();
    let body = http
        .get(&expected_origin)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("fictil-m1-live"), "unexpected body: {body}");

    // Drop IPC client -> running managed app must keep daemon alive past idle_secs=1.
    drop(client);
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert!(
        fictil_sandbox::is_pid_alive(daemon_pid),
        "daemon exited while managed app {app_id} was still running"
    );

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status_live = client.call("get_status", json!({})).await.unwrap();
    assert!(
        status_live["running_apps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(app_id.as_str())),
        "get_status.running_apps missing {app_id}: {status_live}"
    );

    // Relaunch with open_window: false reuses or starts cleanly and exposes root_pid.
    let launched = client
        .call(
            "launch_app",
            json!({ "app_id": app_id, "open_window": false }),
        )
        .await
        .unwrap();
    let root_pid = launched["root_pid"].as_u64().unwrap() as u32;
    assert!(fictil_sandbox::is_pid_alive(root_pid));

    // Logs endpoint responds cleanly.
    let logs = client
        .call("get_app_logs", json!({ "app_id": app_id, "tail": 50 }))
        .await
        .unwrap();
    assert!(logs["lines"].is_array());

    // Stop app kills process tree.
    client
        .call("stop_app", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert!(
        wait_for_pid_exit(root_pid, Duration::from_secs(4)).await,
        "managed app root_pid {root_pid} survived stop_app"
    );

    let status_after_stop = client.call("get_status", json!({})).await.unwrap();
    assert!(
        !status_after_stop["running_apps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(app_id.as_str())),
        "stopped app still listed in running_apps: {status_after_stop}"
    );

    // Delete app removes sandbox directory (including .fictil/history.git) and registry.db row.
    let sandbox_dir = root.join("sandboxes").join(&app_id);
    assert!(sandbox_dir.exists());
    client
        .call("delete_app", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert!(
        !sandbox_dir.exists(),
        "sandbox dir survived delete_app: {}",
        sandbox_dir.display()
    );
    let apps_after = client.call("list_apps", json!({})).await.unwrap();
    assert!(apps_after["apps"].as_array().unwrap().is_empty());

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn secrets_byok_proxy_approval_log_redaction_and_revocation_work_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let fixture = tmp.path().join("byok-py");
    write_byok_python_fixture(&fixture);

    let (mock_base_url, seen_auth, mock_task) = spawn_mock_openai_server().await;
    let pipe = format!(r"\\.\pipe\fictild-m1-byok-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 30);

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    let gateway_port = status["gateway_port"].as_u64().unwrap() as u16;

    // Configure global OpenAI-compatible AI settings + DPAPI key pointing at mock server.
    let global_key = "sk-global-upstream-real-987654";
    client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "provider": "openai_compatible",
                    "model": "gpt-4o-mini",
                    "baseUrl": mock_base_url
                }
            }),
        )
        .await
        .unwrap();
    client
        .call(
            "set_secret",
            json!({ "key": "OPENAI_API_KEY", "value": global_key }),
        )
        .await
        .unwrap();

    // Import fixture -> must pause at awaiting_secrets.
    let imported = client
        .call(
            "import_source",
            json!({
                "source_type": "local_dir",
                "path": fixture.to_string_lossy(),
                "name": "BYOK Fixture"
            }),
        )
        .await
        .unwrap();
    let job_id = imported["job_id"].as_str().unwrap().to_string();
    let app_id = imported["app_id"].as_str().unwrap().to_string();

    let waiting_secrets = wait_for_job_condition(&mut client, &job_id, Duration::from_secs(15), |j| {
        j["phase"]["phase"] == "awaiting_secrets" && j["pending_secrets"].is_array()
    })
    .await;
    assert!(
        waiting_secrets["pending_secrets"]
            .as_array()
            .unwrap()
            .len()
            >= 2
    );

    // Submit per-app secret + enable BYOK proxy.
    let app_secret = "app-private-secret-xyz-112233";
    let submitted = client
        .call(
            "submit_app_secrets",
            json!({
                "app_id": app_id,
                "job_id": job_id,
                "secrets": { "MY_APP_SECRET": app_secret },
                "enable_byok_proxy": true
            }),
        )
        .await
        .unwrap();
    assert_eq!(submitted["ok"], true);
    assert_eq!(submitted["byok_proxy_enabled"], true);

    // Custom server.py triggers Yellow approval card -> approve once.
    let waiting_approval = wait_for_job_condition(&mut client, &job_id, Duration::from_secs(15), |j| {
        j["pending_approval"].is_object()
    })
    .await;
    let approval_id = waiting_approval["pending_approval"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let resp_appr = client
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
    assert_eq!(resp_appr["ok"], true);

    let ready = poll_job(&mut client, &job_id, Duration::from_secs(20)).await;
    assert_eq!(ready["phase"]["phase"], "ready", "job failed: {ready}");

    // Verify per-app secrets.dpapi is encrypted on disk.
    let secrets_dpapi = root.join("sandboxes").join(&app_id).join(".fictil").join("secrets.dpapi");
    let raw_cipher = fs::read(&secrets_dpapi).unwrap();
    assert!(!raw_cipher.windows(app_secret.len()).any(|w| w == app_secret.as_bytes()));

    // Verify secret status exposes key names + flag without plaintext.
    let secret_status = client
        .call("get_app_secret_status", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(secret_status["byok_proxy_enabled"], true);
    assert!(secret_status["configured_keys"]
        .as_array()
        .unwrap()
        .iter()
        .any(|k| k.as_str() == Some("MY_APP_SECRET")));
    let status_text = secret_status.to_string();
    assert!(!status_text.contains(app_secret));
    assert!(!status_text.contains(global_key));

    // Probe BYOK proxy from inside the sandbox app.
    let http = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{gateway_port}")).unwrap())
        .build()
        .unwrap();
    let origin = format!("http://{app_id}.fictil.local/probe-byok");
    let probe: Value = http.get(&origin).send().await.unwrap().json().await.unwrap();
    assert_eq!(probe["status"], 200, "probe failed: {probe}");
    assert_eq!(probe["has_app_secret"], true);
    assert_eq!(probe["byok_key_prefix"], "fictil-tok-");
    assert!(
        seen_auth
            .lock()
            .unwrap()
            .iter()
            .any(|h| h == &format!("Bearer {global_key}")),
        "mock upstream did not receive global key: {:?}",
        seen_auth.lock().unwrap()
    );

    // Logs must redact app secret, global key, and BYOK ephemeral token.
    let logs = client
        .call("get_app_logs", json!({ "app_id": app_id, "tail": 100 }))
        .await
        .unwrap();
    let joined_logs = logs["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined_logs.contains("BOOT_SECRETS"), "logs: {joined_logs}");
    assert!(joined_logs.contains("[REDACTED_SECRET]"), "logs: {joined_logs}");
    assert!(!joined_logs.contains(app_secret), "leaked app secret: {joined_logs}");
    assert!(!joined_logs.contains(global_key), "leaked global key: {joined_logs}");
    assert!(!joined_logs.contains("fictil-tok-"), "leaked BYOK token: {joined_logs}");

    // Revoking BYOK proxy must immediately cause /v1/byok/<app_id>/* to return 401.
    let revoked = client
        .call("revoke_byok_proxy", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(revoked["ok"], true);
    let status_after_revoke = client
        .call("get_app_secret_status", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(status_after_revoke["byok_proxy_enabled"], false);
    let probe_after_revoke: Value = http.get(&origin).send().await.unwrap().json().await.unwrap();
    assert_eq!(
        probe_after_revoke["status"], 401,
        "BYOK proxy stayed accessible after revoke: {probe_after_revoke}"
    );

    // Logs read AFTER revoke_byok_proxy must still redact previously logged fictil-tok-* tokens.
    let logs_after_revoke = client
        .call("get_app_logs", json!({ "app_id": app_id, "tail": 100 }))
        .await
        .unwrap();
    let joined_after_revoke = logs_after_revoke["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined_after_revoke.contains("BOOT_SECRETS"),
        "logs after revoke: {joined_after_revoke}"
    );
    assert!(
        !joined_after_revoke.contains("fictil-tok-"),
        "revoked BYOK token leaked in logs after revoke: {joined_after_revoke}"
    );
    assert!(
        !joined_after_revoke.contains(app_secret),
        "app secret leaked in logs after revoke: {joined_after_revoke}"
    );
    assert!(
        !joined_after_revoke.contains(global_key),
        "global key leaked in logs after revoke: {joined_after_revoke}"
    );

    // Clean teardown.
    client
        .call("delete_app", json!({ "app_id": app_id }))
        .await
        .unwrap();
    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
    mock_task.abort();
}

#[tokio::test]
async fn daemon_shutdown_terminates_all_running_managed_sandbox_trees() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let fixture = tmp.path().join("shutdown-py");
    write_static_python_fixture(&fixture, "<h1>still-running</h1>");

    let pipe = format!(r"\\.\pipe\fictild-m1-shutdown-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 30);

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    let imported = client
        .call(
            "import_source",
            json!({
                "source_type": "local_dir",
                "path": fixture.to_string_lossy(),
                "name": "Shutdown Fixture"
            }),
        )
        .await
        .unwrap();
    let job_id = imported["job_id"].as_str().unwrap().to_string();
    let app_id = imported["app_id"].as_str().unwrap().to_string();
    let ready = poll_job(&mut client, &job_id, Duration::from_secs(30)).await;
    assert_eq!(ready["phase"]["phase"], "ready", "job failed: {ready}");

    let launched = client
        .call(
            "launch_app",
            json!({ "app_id": app_id, "open_window": false }),
        )
        .await
        .unwrap();
    let app_root_pid = launched["root_pid"].as_u64().unwrap() as u32;
    assert!(fictil_sandbox::is_pid_alive(app_root_pid));

    // Shutdown daemon WITHOUT calling stop_app first -> managed tree must die cleanly.
    client.call("shutdown", json!({})).await.unwrap();
    drop(client);

    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(5)).await);
    assert!(
        wait_for_pid_exit(app_root_pid, Duration::from_secs(5)).await,
        "managed app root_pid {app_root_pid} outlived fictild shutdown"
    );
    let _ = daemon.wait();
}

#[tokio::test]
async fn cancel_onboarding_unblocks_awaiting_secrets_and_delete_cleans_up() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let fixture = tmp.path().join("cancel-py");
    write_byok_python_fixture(&fixture);

    let pipe = format!(r"\\.\pipe\fictild-m1-cancel-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    let imported = client
        .call(
            "import_source",
            json!({
                "source_type": "local_dir",
                "path": fixture.to_string_lossy(),
                "name": "Cancel Fixture"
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

    let cancelled = client
        .call("cancel_onboarding", json!({ "job_id": job_id }))
        .await
        .unwrap();
    assert_eq!(cancelled["ok"], true);

    let terminal = poll_job(&mut client, &job_id, Duration::from_secs(5)).await;
    assert_eq!(terminal["phase"]["phase"], "cancelled", "got: {terminal}");

    let err = client
        .call("ensure_runtime", json!({ "kind": "unknown-runtime" }))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("unsupported runtime kind"), "err: {err}");

    client
        .call("delete_app", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert!(!root.join("sandboxes").join(&app_id).exists());

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn set_fictil_root_rejected_while_job_or_app_is_active() {
    let tmp = tempfile::tempdir().unwrap();
    let root1 = tmp.path().join("FictilOne");
    let root2 = tmp.path().join("FictilTwo");
    let byok_fixture = tmp.path().join("awaiting-py");
    let static_fixture = tmp.path().join("running-py");
    write_byok_python_fixture(&byok_fixture);
    write_static_python_fixture(&static_fixture, "<h1>active</h1>");

    let pipe = format!(r"\\.\pipe\fictild-m1-rootlock-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root1, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    // 1. Active onboarding job blocks set_fictil_root.
    let imp1 = client
        .call(
            "import_source",
            json!({
                "source_type": "local_dir",
                "path": byok_fixture.to_string_lossy(),
                "name": "Pending Job"
            }),
        )
        .await
        .unwrap();
    let job1 = imp1["job_id"].as_str().unwrap().to_string();
    let app1 = imp1["app_id"].as_str().unwrap().to_string();
    wait_for_job_condition(&mut client, &job1, Duration::from_secs(15), |j| {
        j["phase"]["phase"] == "awaiting_secrets"
    })
    .await;
    assert!(
        client
            .call("set_fictil_root", json!({ "root": root2.to_string_lossy() }))
            .await
            .is_err(),
        "set_fictil_root unexpectedly succeeded while onboarding job was active"
    );
    client
        .call("cancel_onboarding", json!({ "job_id": job1 }))
        .await
        .unwrap();
    poll_job(&mut client, &job1, Duration::from_secs(5)).await;
    client
        .call("delete_app", json!({ "app_id": app1 }))
        .await
        .unwrap();

    // 2. Active managed app blocks set_fictil_root.
    let imp2 = client
        .call(
            "import_source",
            json!({
                "source_type": "local_dir",
                "path": static_fixture.to_string_lossy(),
                "name": "Running App"
            }),
        )
        .await
        .unwrap();
    let job2 = imp2["job_id"].as_str().unwrap().to_string();
    let app2 = imp2["app_id"].as_str().unwrap().to_string();
    let ready = poll_job(&mut client, &job2, Duration::from_secs(30)).await;
    assert_eq!(ready["phase"]["phase"], "ready", "job failed: {ready}");
    assert!(
        client
            .call("set_fictil_root", json!({ "root": root2.to_string_lossy() }))
            .await
            .is_err(),
        "set_fictil_root unexpectedly succeeded while managed app was running"
    );

    // 3. Once stopped, set_fictil_root succeeds again.
    client
        .call("stop_app", json!({ "app_id": app2 }))
        .await
        .unwrap();
    let switched = client
        .call("set_fictil_root", json!({ "root": root2.to_string_lossy() }))
        .await
        .unwrap();
    assert_eq!(
        switched["fictil_root"].as_str(),
        Some(root2.to_string_lossy().as_ref())
    );

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn submit_app_secrets_validates_all_keys_before_mutating_dpapi() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let fixture = tmp.path().join("atomic-secrets-py");
    write_static_python_fixture(&fixture, "<h1>atomic</h1>");

    let pipe = format!(r"\\.\pipe\fictild-m1-atomic-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    let imported = client
        .call(
            "import_source",
            json!({
                "source_type": "local_dir",
                "path": fixture.to_string_lossy(),
                "name": "Atomic Secrets"
            }),
        )
        .await
        .unwrap();
    let job_id = imported["job_id"].as_str().unwrap().to_string();
    let app_id = imported["app_id"].as_str().unwrap().to_string();
    let ready = poll_job(&mut client, &job_id, Duration::from_secs(30)).await;
    assert_eq!(ready["phase"]["phase"], "ready", "job failed: {ready}");

    let err = client
        .call(
            "submit_app_secrets",
            json!({
                "app_id": app_id,
                "secrets": {
                    "VALID_KEY": "should-not-be-written",
                    "BAD=KEY": "invalid"
                },
                "enable_byok_proxy": false
            }),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("invalid secret key name"),
        "unexpected error: {err}"
    );

    let status = client
        .call("get_app_secret_status", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(status["configured_keys"], json!([]));
    assert!(!root
        .join("sandboxes")
        .join(&app_id)
        .join(".fictil")
        .join("secrets.dpapi")
        .exists());

    client
        .call("delete_app", json!({ "app_id": app_id }))
        .await
        .unwrap();
    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn delete_app_racing_with_in_flight_launch_leaves_no_orphans_or_resurrected_state() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let fixture = tmp.path().join("slow-launch-py");
    let pid_file = tmp.path().join("slow.pid");
    write_static_python_fixture(&fixture, "<h1>slow</h1>");

    let pipe = format!(r"\\.\pipe\fictild-m1-race-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    let imported = client
        .call(
            "import_source",
            json!({
                "source_type": "local_dir",
                "path": fixture.to_string_lossy(),
                "name": "Race App"
            }),
        )
        .await
        .unwrap();
    let job_id = imported["job_id"].as_str().unwrap().to_string();
    let app_id = imported["app_id"].as_str().unwrap().to_string();
    let ready = poll_job(&mut client, &job_id, Duration::from_secs(30)).await;
    assert_eq!(ready["phase"]["phase"], "ready", "job failed: {ready}");
    client
        .call("stop_app", json!({ "app_id": app_id }))
        .await
        .unwrap();

    // Replace sandbox script/manifest with a slow-starting HTTP server that records its PID first.
    let sandbox_dir = root.join("sandboxes").join(&app_id);
    let slow_py = r#"import os, sys, time
from http.server import BaseHTTPRequestHandler, HTTPServer
with open(r'__PID_FILE__', 'w') as f:
    f.write(str(os.getpid()))
    f.flush()
time.sleep(3.0)
port = int(sys.argv[1])
class H(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'ok')
HTTPServer(('127.0.0.1', port), H).serve_forever()
"#
    .replace("__PID_FILE__", &pid_file.to_string_lossy());
    fs::write(sandbox_dir.join("workspace").join("slow.py"), slow_py).unwrap();
    let slow_manifest = json!({
        "$schema": "https://fictil.dev/schemas/manifest-v1.json",
        "schemaVersion": 1,
        "id": app_id,
        "name": "Race App",
        "kind": "web",
        "runtimes": {},
        "requiredSecrets": [],
        "setup": [],
        "start": {
            "cmd": "python",
            "args": ["-u", "slow.py", "{{PORT}}"],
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
            "title": "Race App"
        },
        "userdataPaths": ["data"],
        "source": {
            "type": "local",
            "importedAt": "2026-12-30T00:00:00Z"
        }
    });
    fs::write(
        sandbox_dir.join("fictil.manifest.json"),
        serde_json::to_vec_pretty(&slow_manifest).unwrap(),
    )
    .unwrap();
    fs::create_dir_all(sandbox_dir.join(".fictil")).unwrap();
    fs::write(
        sandbox_dir.join(".fictil").join("approved_start.json"),
        serde_json::to_vec_pretty(&json!({
            "cmd": "python",
            "args": ["-u", "slow.py", "{{PORT}}"],
            "cwd": "."
        }))
        .unwrap(),
    )
    .unwrap();

    // Start slow launch on a dedicated client connection.
    let launch_pipe = pipe.clone();
    let launch_app_id = app_id.clone();
    let launch_task = tokio::spawn(async move {
        let mut launch_client = IpcClient::connect_with_retry(&launch_pipe, Duration::from_secs(3))
            .await
            .unwrap();
        launch_client
            .call(
                "launch_app",
                json!({ "app_id": launch_app_id, "open_window": false }),
            )
            .await
    });

    // Wait until the slow Python child has actually started and is blocking in readiness wait.
    let start = Instant::now();
    let spawned_pid: u32 = loop {
        if let Ok(raw) = fs::read_to_string(&pid_file) {
            if let Ok(pid) = raw.trim().parse::<u32>() {
                break pid;
            }
        }
        assert!(start.elapsed() < Duration::from_secs(5), "slow.py never wrote PID file");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    // Race delete_app against the in-flight launch_app.
    let del_start = Instant::now();
    client
        .call("delete_app", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert!(
        del_start.elapsed() < Duration::from_secs(5),
        "delete_app blocked too long on in-flight launch: {:?}",
        del_start.elapsed()
    );

    let launch_res = launch_task.await.unwrap();
    assert!(
        launch_res.is_err(),
        "in-flight launch_app unexpectedly succeeded after delete_app: {launch_res:?}"
    );
    assert!(
        wait_for_pid_exit(spawned_pid, Duration::from_secs(4)).await,
        "orphan child pid {spawned_pid} survived delete_app during launch"
    );
    assert!(!sandbox_dir.exists(), "sandbox dir survived racing delete_app");
    let apps = client.call("list_apps", json!({})).await.unwrap();
    assert!(apps["apps"].as_array().unwrap().is_empty());
    let status = client.call("get_status", json!({})).await.unwrap();
    assert!(status["running_apps"].as_array().unwrap().is_empty());

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn launch_app_rejects_tampered_yellow_start_and_byok_live_updates_and_status_flag() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let fixture = tmp.path().join("byok-live-py");
    write_byok_python_fixture(&fixture);

    let (mock_url_1, seen_auth_1, mock_task_1) = spawn_mock_openai_server().await;
    let (mock_url_2, seen_auth_2, mock_task_2) = spawn_mock_openai_server().await;
    let pipe = format!(r"\\.\pipe\fictild-m1-livebyok-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 30);

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    let gateway_port = status["gateway_port"].as_u64().unwrap() as u16;

    client
        .call(
            "update_settings",
            json!({
                "ai": { "provider": "openai_compatible", "model": "gpt-4o-mini", "baseUrl": mock_url_1 }
            }),
        )
        .await
        .unwrap();
    client
        .call("set_secret", json!({ "key": "OPENAI_API_KEY", "value": "sk-key-one-111" }))
        .await
        .unwrap();

    let imported = client
        .call(
            "import_source",
            json!({ "source_type": "local_dir", "path": fixture.to_string_lossy(), "name": "LiveByok" }),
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
                "secrets": { "MY_APP_SECRET": "app-sec-1" },
                "enable_byok_proxy": true
            }),
        )
        .await
        .unwrap();
    let waiting_approval = wait_for_job_condition(&mut client, &job_id, Duration::from_secs(15), |j| {
        j["pending_approval"].is_object()
    })
    .await;
    client
        .call(
            "respond_approval",
            json!({
                "job_id": job_id,
                "approval_id": waiting_approval["pending_approval"]["id"],
                "decision": "allow_once"
            }),
        )
        .await
        .unwrap();
    let ready = poll_job(&mut client, &job_id, Duration::from_secs(20)).await;
    assert_eq!(ready["phase"]["phase"], "ready", "job failed: {ready}");

    let sec_status_openai = client
        .call("get_app_secret_status", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(sec_status_openai["byok_supported"], true);

    let http = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{gateway_port}")).unwrap())
        .build()
        .unwrap();
    let origin = format!("http://{app_id}.fictil.local/probe-byok");
    let p1: Value = http.get(&origin).send().await.unwrap().json().await.unwrap();
    assert_eq!(p1["status"], 200);
    assert!(seen_auth_1.lock().unwrap().iter().any(|h| h == "Bearer sk-key-one-111"));

    // Live-update settings.ai AND OPENAI_API_KEY without restarting the app!
    client
        .call(
            "update_settings",
            json!({
                "ai": { "provider": "openai_compatible", "model": "gpt-4o-mini", "baseUrl": mock_url_2 }
            }),
        )
        .await
        .unwrap();
    client
        .call("set_secret", json!({ "key": "OPENAI_API_KEY", "value": "sk-key-two-222" }))
        .await
        .unwrap();
    let p2: Value = http.get(&origin).send().await.unwrap().json().await.unwrap();
    assert_eq!(p2["status"], 200);
    assert!(
        seen_auth_2.lock().unwrap().iter().any(|h| h == "Bearer sk-key-two-222"),
        "expected live-updated BYOK lease to hit upstream 2 with key 2; saw {:?}",
        seen_auth_2.lock().unwrap()
    );

    // Switching to Anthropic flips byok_supported to false, while an already-running
    // OpenAI-compatible BYOK proxy preserves its existing upstream (Design Spec §4.1 Ruling #1).
    client
        .call(
            "update_settings",
            json!({ "ai": { "provider": "anthropic", "model": "claude-sonnet-4-5", "baseUrl": null } }),
        )
        .await
        .unwrap();
    let sec_status_ant = client
        .call("get_app_secret_status", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(sec_status_ant["byok_supported"], false);
    let p3: Value = http.get(&origin).send().await.unwrap().json().await.unwrap();
    assert_eq!(p3["status"], 200);

    // Stop app, tamper with fictil.manifest.json start args without updating approved_start.json -> rejected.
    client.call("stop_app", json!({ "app_id": app_id })).await.unwrap();
    let sandbox_dir = root.join("sandboxes").join(&app_id);
    let manifest_path = sandbox_dir.join("fictil.manifest.json");
    let mut manifest_val: Value = serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest_val["start"]["args"] = json!(["-c", "print('tampered')"]);
    fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest_val).unwrap()).unwrap();

    let err = client
        .call("launch_app", json!({ "app_id": app_id, "open_window": false }))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("requires re-approval"),
        "expected re-approval error, got: {err}"
    );

    // Deleting sandbox root fictil.manifest.json must NOT fall back to workspace/fictil.manifest.json.
    fs::remove_file(&manifest_path).unwrap();
    let err_missing = client
        .call("launch_app", json!({ "app_id": app_id, "open_window": false }))
        .await
        .unwrap_err();
    assert!(
        err_missing.to_string().contains("no safe fictil.manifest.json"),
        "expected missing sandbox manifest error, got: {err_missing}"
    );

    client.call("delete_app", json!({ "app_id": app_id })).await.unwrap();
    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
    mock_task_1.abort();
    mock_task_2.abort();
}
