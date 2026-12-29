use kiln_ipc::IpcClient;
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
        if !kiln_sandbox::is_pid_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    !kiln_sandbox::is_pid_alive(pid)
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
        "$schema": "https://appkiln.dev/schemas/manifest-v1.json",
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
        dir.join("kiln.manifest.json"),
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
                "byok_key_prefix": byok_key[:9],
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
        "$schema": "https://appkiln.dev/schemas/manifest-v1.json",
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
        dir.join("kiln.manifest.json"),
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
    Command::new(env!("CARGO_BIN_EXE_appkilnd"))
        .args([
            "--pipe",
            pipe,
            "--kiln-root",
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
    let root = tmp.path().join("Kiln");
    let pipe = format!(r"\\.\pipe\appkilnd-m1-tpl-{}", uuid::Uuid::new_v4());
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
    let root = tmp.path().join("Kiln");
    let fixture = tmp.path().join("static-py");
    write_static_python_fixture(&fixture, "<h1>kiln-m1-live</h1>");

    let pipe = format!(r"\\.\pipe\appkilnd-m1-import-{}", uuid::Uuid::new_v4());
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
    let expected_origin = format!("http://{app_id}.kiln.local/");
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

    // Live HTTP must be served at http://<app_id>.kiln.local/ via kiln-gateway.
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
    assert!(body.contains("kiln-m1-live"), "unexpected body: {body}");

    // Drop IPC client -> running managed app must keep daemon alive past idle_secs=1.
    drop(client);
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert!(
        kiln_sandbox::is_pid_alive(daemon_pid),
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
    assert!(kiln_sandbox::is_pid_alive(root_pid));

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

    // Delete app removes sandbox directory (including .kiln/history.git) and registry.db row.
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
    let root = tmp.path().join("Kiln");
    let fixture = tmp.path().join("byok-py");
    write_byok_python_fixture(&fixture);

    let (mock_base_url, seen_auth, mock_task) = spawn_mock_openai_server().await;
    let pipe = format!(r"\\.\pipe\appkilnd-m1-byok-{}", uuid::Uuid::new_v4());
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
    let secrets_dpapi = root.join("sandboxes").join(&app_id).join(".kiln").join("secrets.dpapi");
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
    let origin = format!("http://{app_id}.kiln.local/probe-byok");
    let probe: Value = http.get(&origin).send().await.unwrap().json().await.unwrap();
    assert_eq!(probe["status"], 200, "probe failed: {probe}");
    assert_eq!(probe["has_app_secret"], true);
    assert_eq!(probe["byok_key_prefix"], "kiln-tok-");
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
    assert!(!joined_logs.contains("kiln-tok-"), "leaked BYOK token: {joined_logs}");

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
    let root = tmp.path().join("Kiln");
    let fixture = tmp.path().join("shutdown-py");
    write_static_python_fixture(&fixture, "<h1>still-running</h1>");

    let pipe = format!(r"\\.\pipe\appkilnd-m1-shutdown-{}", uuid::Uuid::new_v4());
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
    assert!(kiln_sandbox::is_pid_alive(app_root_pid));

    // Shutdown daemon WITHOUT calling stop_app first -> managed tree must die cleanly.
    client.call("shutdown", json!({})).await.unwrap();
    drop(client);

    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(5)).await);
    assert!(
        wait_for_pid_exit(app_root_pid, Duration::from_secs(5)).await,
        "managed app root_pid {app_root_pid} outlived appkilnd shutdown"
    );
    let _ = daemon.wait();
}

#[tokio::test]
async fn cancel_onboarding_unblocks_awaiting_secrets_and_delete_cleans_up() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Kiln");
    let fixture = tmp.path().join("cancel-py");
    write_byok_python_fixture(&fixture);

    let pipe = format!(r"\\.\pipe\appkilnd-m1-cancel-{}", uuid::Uuid::new_v4());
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
