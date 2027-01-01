use async_trait::async_trait;
use fictil_core::{AppRecord, AppState, FictilManifest, FictilRoot, RegistryDb};
use fictil_ipc::{IpcClient, IpcServer, RpcError, RpcHandler};
use fictil_snapshot::SnapshotEngine;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const TINY_PNG_BASE64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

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

fn seed_app_sandbox(
    root_dir: &Path,
    app_id: &str,
    name: &str,
    state: AppState,
    manifest: &FictilManifest,
    approve_start: bool,
) -> PathBuf {
    let fictil_root = FictilRoot::new(root_dir.to_path_buf()).unwrap();
    fictil_root.ensure_layout().unwrap();
    let sandbox_dir = fictil_root.try_sandbox_dir(app_id).unwrap();
    let workspace_dir = sandbox_dir.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();
    fs::create_dir_all(sandbox_dir.join("userdata")).unwrap();
    fs::create_dir_all(sandbox_dir.join(".fictil")).unwrap();
    manifest
        .save(&sandbox_dir.join("fictil.manifest.json"))
        .unwrap();

    if approve_start {
        let cwd = manifest.start.cwd.as_deref().unwrap_or(".");
        fs::write(
            sandbox_dir.join(".fictil").join("approved_start.json"),
            serde_json::to_vec_pretty(&json!({
                "cmd": manifest.start.cmd,
                "args": manifest.start.args,
                "cwd": cwd,
            }))
            .unwrap(),
        )
        .unwrap();
    }

    let db = RegistryDb::open(&fictil_root.registry_path()).unwrap();
    let now = "2026-12-30T00:00:00Z".to_string();
    db.upsert_app(&AppRecord {
        id: app_id.to_string(),
        sync_id: None,
        name: name.to_string(),
        state,
        kind: manifest.kind,
        sandbox_path: sandbox_dir.clone(),
        shortcut_paths: vec![],
        installed_tag: (state == AppState::Installed).then(|| "v1.0.0".to_string()),
        created_at: now.clone(),
        updated_at: now,
    })
    .unwrap();
    sandbox_dir
}

fn make_node_hybrid_manifest(app_id: &str, name: &str) -> FictilManifest {
    serde_json::from_value(json!({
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
        "build": {
            "cmd": "node",
            "args": ["build.js"],
            "staticDist": "dist"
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
            "importedAt": "2026-12-30T00:00:00Z"
        }
    }))
    .unwrap()
}

fn write_node_dev_server(workspace_dir: &Path, pid_file: &Path, response_body: &str) {
    let pid_literal = serde_json::to_string(&pid_file.to_string_lossy().to_string()).unwrap();
    let body_literal = serde_json::to_string(response_body).unwrap();
    let script = format!(
        r#"const fs = require('fs');
const http = require('http');
const port = Number(process.argv[2]);
const bootId = process.pid + '-' + Date.now() + '-' + Math.random().toString(36).slice(2);
fs.writeFileSync({pid_literal}, String(process.pid));
const server = http.createServer((req, res) => {{
  res.writeHead(200, {{ 'Content-Type': 'text/html; charset=utf-8' }});
  res.end({body_literal} + '<!--boot:' + bootId + '-->');
}});
server.listen(port, '127.0.0.1');
"#
    );
    fs::write(workspace_dir.join("server.js"), script).unwrap();
}

fn gateway_client(gateway_port: u16) -> reqwest::Client {
    reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{gateway_port}")).unwrap())
        .build()
        .unwrap()
}

struct MockRunnerHandler {
    received: Arc<Mutex<Vec<(String, Value)>>>,
}

#[async_trait]
impl RpcHandler for MockRunnerHandler {
    async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.received
            .lock()
            .unwrap()
            .push((method.to_string(), params));
        match method {
            "capture_preview" => Ok(json!({
                "png_base64": TINY_PNG_BASE64,
                "width": 1,
                "height": 1,
                "source": "webview2"
            })),
            "set_pick_mode" | "set_border_style" | "reload_page" | "focus_window" | "shutdown" => {
                Ok(json!({ "ok": true }))
            }
            "get_window_bounds" => Ok(json!({
                "hwnd": 12345,
                "rect": { "left": 10, "top": 20, "right": 810, "bottom": 620 },
                "work_area": { "left": 0, "top": 0, "right": 1920, "bottom": 1040 },
                "dpi": 96,
                "visible": true,
                "minimized": false,
                "mode": "web"
            })),
            other => Err(RpcError::method_not_found(other)),
        }
    }
}

#[tokio::test]
async fn hybrid_static_to_dev_upgrade_and_rebuild_back_to_static() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pid_file = tmp.path().join("dev_server.pid");
    let app_id = "hybrid-demo";
    let manifest = make_node_hybrid_manifest(app_id, "Hybrid Demo");
    let sandbox_dir = seed_app_sandbox(&root, app_id, "Hybrid Demo", AppState::Installed, &manifest, true);
    let workspace = sandbox_dir.join("workspace");

    fs::write(workspace.join("marker.txt"), "STATIC_BUILD_V1").unwrap();
    fs::write(
        workspace.join("build.js"),
        r#"const fs = require('fs');
const path = require('path');
const text = fs.readFileSync('marker.txt', 'utf8').trim();
fs.mkdirSync('dist', { recursive: true });
fs.writeFileSync(path.join('dist', 'index.html'), '<h1>' + text + '</h1>');
"#,
    )
    .unwrap();
    fs::create_dir_all(workspace.join("dist")).unwrap();
    fs::write(workspace.join("dist").join("index.html"), "<h1>STATIC_BUILD_V1</h1>").unwrap();
    write_node_dev_server(&workspace, &pid_file, "<h1>DEV_SERVER_LIVE</h1>");

    let pipe = format!(r"\\.\pipe\fictild-m2-hybrid-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    let gateway_port = status["gateway_port"].as_u64().unwrap() as u16;
    let http = gateway_client(gateway_port);
    let origin = format!("http://{app_id}.fictil.local/");

    // 1. launch_app serves Installed web app straight from StaticDist with no backend process.
    let launched = client
        .call("launch_app", json!({ "app_id": app_id, "open_window": false }))
        .await
        .unwrap();
    assert_eq!(launched["serve_mode"], "static_dist", "got: {launched}");
    assert_eq!(launched["root_pid"], 0, "expected no backend PID: {launched}");
    assert!(!pid_file.exists(), "dev server should not have spawned in static_dist");
    let body_v1 = http.get(&origin).send().await.unwrap().text().await.unwrap();
    assert!(body_v1.contains("STATIC_BUILD_V1"), "body_v1: {body_v1}");

    // 2. open_companion_session upgrades StaticDist -> DevServer.
    let session = client
        .call("open_companion_session", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(session["serve_mode"], "dev_server", "session: {session}");
    assert_eq!(session["app_id"], app_id);
    let dev_pid: u32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    assert!(fictil_sandbox::is_pid_alive(dev_pid), "dev server PID should be alive");
    let body_dev = http.get(&origin).send().await.unwrap().text().await.unwrap();
    assert!(body_dev.contains("DEV_SERVER_LIVE"), "body_dev: {body_dev}");

    // 3. close_companion_session rebuilds incrementally and switches back to StaticDist.
    fs::write(workspace.join("marker.txt"), "STATIC_BUILD_V2").unwrap();
    let closed = client
        .call("close_companion_session", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(closed["ok"], true);
    assert_eq!(closed["rebuild"]["status"], "switched_to_static", "closed: {closed}");
    assert!(
        wait_for_pid_exit(dev_pid, Duration::from_secs(4)).await,
        "dev server PID {dev_pid} survived switch back to static_dist"
    );
    let body_v2 = http.get(&origin).send().await.unwrap().text().await.unwrap();
    assert!(body_v2.contains("STATIC_BUILD_V2"), "body_v2: {body_v2}");

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn hybrid_rebuild_failure_gracefully_falls_back_to_dev_server() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pid_file = tmp.path().join("fallback_dev.pid");
    let app_id = "fallback-demo";
    let secret = "sk-m2-build-secret-do-not-leak-777";
    let manifest = make_node_hybrid_manifest(app_id, "Fallback Demo");
    let sandbox_dir = seed_app_sandbox(&root, app_id, "Fallback Demo", AppState::Installed, &manifest, true);
    let workspace = sandbox_dir.join("workspace");

    fs::create_dir_all(workspace.join("dist")).unwrap();
    fs::write(workspace.join("dist").join("index.html"), "<h1>OLD_STATIC</h1>").unwrap();
    fs::write(
        workspace.join("build.js"),
        format!("console.error('compile failed with {secret}'); process.exit(1);\n"),
    )
    .unwrap();
    write_node_dev_server(&workspace, &pid_file, "<h1>DEV_SERVER_STILL_ALIVE</h1>");

    let pipe = format!(r"\\.\pipe\fictild-m2-fallback-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    let gateway_port = status["gateway_port"].as_u64().unwrap() as u16;
    let http = gateway_client(gateway_port);
    let origin = format!("http://{app_id}.fictil.local/");

    client
        .call(
            "submit_app_secrets",
            json!({
                "app_id": app_id,
                "secrets": { "BUILD_SECRET": secret },
                "enable_byok_proxy": false
            }),
        )
        .await
        .unwrap();

    client
        .call("launch_app", json!({ "app_id": app_id, "open_window": false }))
        .await
        .unwrap();
    let session = client
        .call("open_companion_session", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(session["serve_mode"], "dev_server");
    let dev_pid: u32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();

    let rebuild = client
        .call("trigger_app_rebuild", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(rebuild["status"], "fallback_to_dev", "rebuild: {rebuild}");
    let err_text = rebuild["error"].as_str().unwrap_or("");
    assert!(
        err_text.contains("[REDACTED_SECRET]"),
        "expected redacted secret placeholder in error: {err_text}"
    );
    assert!(
        !err_text.contains(secret),
        "raw secret leaked in rebuild error: {err_text}"
    );
    assert!(fictil_sandbox::is_pid_alive(dev_pid), "dev server must stay alive on rebuild failure");
    let body = http.get(&origin).send().await.unwrap().text().await.unwrap();
    assert!(body.contains("DEV_SERVER_STILL_ALIVE"), "unexpected body: {body}");

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    assert!(wait_for_pid_exit(dev_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn browser_errors_and_ear_tab_events_redact_secrets_and_queue_companion_open() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let app_id = "events-demo";
    let secret = "super-secret-browser-err-555";
    let manifest = make_node_hybrid_manifest(app_id, "Events Demo");
    seed_app_sandbox(&root, app_id, "Events Demo", AppState::Draft, &manifest, true);

    let pipe = format!(r"\\.\pipe\fictild-m2-events-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    client
        .call(
            "submit_app_secrets",
            json!({
                "app_id": app_id,
                "secrets": { "MY_APP_SECRET": secret },
                "enable_byok_proxy": false
            }),
        )
        .await
        .unwrap();

    // Report browser error containing the secret and duplicate ear-tab clicks.
    client
        .call(
            "report_runner_event",
            json!({
                "app_id": app_id,
                "pid": 1234,
                "event": {
                    "event": "browser_error",
                    "entry": {
                        "kind": "console_error",
                        "message": format!("token leak {secret}"),
                        "source": format!("http://{app_id}.fictil.local/app.js?k={secret}"),
                        "status": 500,
                        "timestamp_ms": 1700000000000u64
                    }
                }
            }),
        )
        .await
        .unwrap();
    for _ in 0..2 {
        client
            .call(
                "report_runner_event",
                json!({
                    "app_id": app_id,
                    "pid": 1234,
                    "event": { "event": "ear_tab_clicked" }
                }),
            )
            .await
            .unwrap();
    }

    let errs = client
        .call("get_app_browser_errors", json!({ "app_id": app_id, "clear": true }))
        .await
        .unwrap();
    let list = errs["errors"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    let msg = list[0]["message"].as_str().unwrap();
    let src = list[0]["source"].as_str().unwrap();
    assert!(msg.contains("[REDACTED_SECRET]"), "msg: {msg}");
    assert!(!msg.contains(secret), "leaked secret in msg: {msg}");
    assert!(!src.contains(secret), "leaked secret in source: {src}");

    let errs_after = client
        .call("get_app_browser_errors", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert!(errs_after["errors"].as_array().unwrap().is_empty());

    let polled = client.call("poll_companion_requests", json!({})).await.unwrap();
    let reqs = polled["requests"].as_array().unwrap();
    assert_eq!(reqs.len(), 1, "expected deduplicated ear-tab request: {polled}");
    assert_eq!(reqs[0]["app_id"], app_id);
    let polled_again = client.call("poll_companion_requests", json!({})).await.unwrap();
    assert!(polled_again["requests"].as_array().unwrap().is_empty());

    // Wire a mock runner control pipe to verify capture_preview, pick mode, bounds, and border broadcast.
    let runner_pipe = format!(r"\\.\pipe\fictil-runner-{app_id}-{}", uuid::Uuid::new_v4());
    let received = Arc::new(Mutex::new(Vec::new()));
    let server = IpcServer::bind(&runner_pipe).unwrap();
    let runner_cancel = CancellationToken::new();
    let runner_task = tokio::spawn(server.serve(
        Arc::new(MockRunnerHandler {
            received: Arc::clone(&received),
        }),
        runner_cancel.clone(),
    ));

    client
        .call(
            "register_runner_control",
            json!({
                "app_id": app_id,
                "pid": std::process::id(),
                "hwnd": 12345,
                "control_pipe": runner_pipe,
                "mode": "web"
            }),
        )
        .await
        .unwrap();

    let shot = client
        .call("capture_app_screenshot", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(shot["png_base64"], TINY_PNG_BASE64);
    assert_eq!(shot["source"], "webview2");

    let pick = client
        .call("set_element_pick_mode", json!({ "app_id": app_id, "enabled": true }))
        .await
        .unwrap();
    assert_eq!(pick["ok"], true);
    assert_eq!(pick["supported"], true);

    let bounds = client
        .call("get_app_window_bounds", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(bounds["hwnd"], 12345);

    client
        .call("update_settings", json!({ "borderVisible": false, "borderWidthPx": 4 }))
        .await
        .unwrap();
    let start = Instant::now();
    loop {
        let seen_border = received
            .lock()
            .unwrap()
            .iter()
            .any(|(m, p)| m == "set_border_style" && p["visible"] == false && p["width_px"] == 4);
        if seen_border {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(3), "runner did not receive set_border_style");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    client
        .call(
            "unregister_runner_control",
            json!({ "app_id": app_id, "pid": std::process::id() }),
        )
        .await
        .unwrap();
    runner_cancel.cancel();
    let _ = runner_task.await;

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn rollback_app_snapshot_stops_app_restores_safely_syncs_deps_and_relaunches() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pid_file = tmp.path().join("rollback_server.pid");
    let app_id = "rollback-demo";
    let manifest: FictilManifest = serde_json::from_value(json!({
        "$schema": "https://fictil.dev/schemas/manifest-v1.json",
        "schemaVersion": 1,
        "id": app_id,
        "name": "Rollback Demo",
        "kind": "web",
        "runtimes": {},
        "requiredSecrets": [],
        "setup": [
            { "cmd": "node", "args": ["setup.js"] }
        ],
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
            "title": "Rollback Demo"
        },
        "userdataPaths": ["data"],
        "source": {
            "type": "local",
            "importedAt": "2026-12-30T00:00:00Z"
        }
    }))
    .unwrap();

    let sandbox_dir = seed_app_sandbox(&root, app_id, "Rollback Demo", AppState::Draft, &manifest, true);
    let workspace = sandbox_dir.join("workspace");
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(workspace.join("src").join("app.txt"), "v1").unwrap();
    fs::write(workspace.join("package.json"), r#"{"name":"rb","version":"1.0.0"}"#).unwrap();
    fs::write(
        workspace.join("setup.js"),
        "require('fs').writeFileSync('deps_synced.marker', 'synced');\n",
    )
    .unwrap();
    write_node_dev_server(&workspace, &pid_file, "<h1>ROLLBACK_APP_OK</h1>");
    fs::write(sandbox_dir.join("userdata").join("profile.txt"), "v1-data").unwrap();

    let engine = SnapshotEngine::new(sandbox_dir.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let v1 = engine.commit_snapshot("initial v1").unwrap();
    engine
        .backup_runtime_data("HEAD", &manifest, 50 * 1024 * 1024)
        .unwrap();

    // Mutate source, package.json, extra AI file, live userdata, and unlisted user file; commit v2.
    fs::write(workspace.join("src").join("app.txt"), "v2").unwrap();
    fs::write(workspace.join("package.json"), r#"{"name":"rb","version":"2.0.0"}"#).unwrap();
    fs::write(workspace.join("extra_ai.txt"), "remove-me").unwrap();
    fs::write(sandbox_dir.join("userdata").join("profile.txt"), "v2-live-data").unwrap();
    let _v2 = engine.commit_snapshot("change v2").unwrap();
    // Unlisted user file created after commits must remain untouched by rollback.
    fs::write(workspace.join("user_file.txt"), "keep-me").unwrap();

    let pipe = format!(r"\\.\pipe\fictild-m2-rollback-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    let gateway_port = status["gateway_port"].as_u64().unwrap() as u16;
    let http = gateway_client(gateway_port);
    let origin = format!("http://{app_id}.fictil.local/");

    // Launch app so rollback must stop it and relaunch afterwards.
    let launched = client
        .call("launch_app", json!({ "app_id": app_id, "open_window": false }))
        .await
        .unwrap();
    let old_pid = launched["root_pid"].as_u64().unwrap() as u32;
    assert!(fictil_sandbox::is_pid_alive(old_pid));
    let body_before = http.get(&origin).send().await.unwrap().text().await.unwrap();

    let snaps = client
        .call("list_app_snapshots", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert!(snaps["snapshots"].as_array().unwrap().len() >= 2, "snaps: {snaps}");

    let rb = client
        .call(
            "rollback_app_snapshot",
            json!({
                "app_id": app_id,
                "target_rev": v1.rev,
                "restore_data": false
            }),
        )
        .await
        .unwrap();
    let new_pid: u32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    assert_eq!(rb["report"]["restoredData"], false, "rb: {rb}");
    assert_eq!(rb["deps_synced"], true, "rb: {rb}");
    assert_eq!(rb["relaunched"], true, "rb: {rb}");
    assert_eq!(fs::read_to_string(workspace.join("src").join("app.txt")).unwrap(), "v1");
    assert!(!workspace.join("extra_ai.txt").exists(), "extra_ai.txt should be removed");
    assert_eq!(fs::read_to_string(workspace.join("user_file.txt")).unwrap(), "keep-me");
    assert_eq!(
        fs::read_to_string(sandbox_dir.join("userdata").join("profile.txt")).unwrap(),
        "v2-live-data"
    );
    assert!(workspace.join("deps_synced.marker").is_file(), "setup.js did not run on dep change");

    assert!(fictil_sandbox::is_pid_alive(new_pid));
    if new_pid != old_pid {
        assert!(
            wait_for_pid_exit(old_pid, Duration::from_secs(4)).await,
            "old PID {old_pid} was not stopped (new_pid={new_pid})"
        );
    }
    let body = http.get(&origin).send().await.unwrap().text().await.unwrap();
    assert!(body.contains("ROLLBACK_APP_OK"), "body: {body}");
    assert_ne!(
        body, body_before,
        "server instance did not restart across rollback_app_snapshot"
    );

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    assert!(wait_for_pid_exit(new_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn companion_session_prevents_idle_exit_and_cleans_up_on_delete_app() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let app_id = "idle-companion";
    let manifest = make_node_hybrid_manifest(app_id, "Idle Companion");
    let sandbox_dir = seed_app_sandbox(&root, app_id, "Idle Companion", AppState::Draft, &manifest, true);

    let pipe = format!(r"\\.\pipe\fictild-m2-idle-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 1);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    let session = client
        .call("open_companion_session", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(session["app_id"], app_id);
    assert_eq!(session["status"], "idle");

    // Dropping IPC client must NOT let daemon exit while Companion session is open.
    drop(client);
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert!(
        fictil_sandbox::is_pid_alive(daemon_pid),
        "daemon exited prematurely while Companion session was open"
    );

    // Closing Companion session allows idle exit.
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    client
        .call("close_companion_session", json!({ "app_id": app_id }))
        .await
        .unwrap();
    drop(client);
    assert!(
        wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await,
        "daemon did not exit after closing Companion session"
    );
    let _ = daemon.wait();

    // Re-open daemon with idle_secs=1, open Companion session, delete_app must tear down session cleanly.
    assert!(sandbox_dir.is_dir());
    let pipe2 = format!(r"\\.\pipe\fictild-m2-del-{}", uuid::Uuid::new_v4());
    let mut daemon2 = spawn_daemon(&pipe2, &root, 1);
    let mut client2 = IpcClient::connect_with_retry(&pipe2, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon2_pid = client2.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;
    client2
        .call("open_companion_session", json!({ "app_id": app_id }))
        .await
        .unwrap();
    client2
        .call("delete_app", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert!(!sandbox_dir.exists());
    drop(client2);
    assert!(
        wait_for_pid_exit(daemon2_pid, Duration::from_secs(4)).await,
        "daemon2 did not exit after delete_app cleared Companion session"
    );
    let _ = daemon2.wait();
}

#[tokio::test]
async fn rollback_dirty_package_json_to_head_syncs_deps() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pid_file = tmp.path().join("dirty_rb.pid");
    let app_id = "dirty-dep-rb";
    let manifest: FictilManifest = serde_json::from_value(json!({
        "$schema": "https://fictil.dev/schemas/manifest-v1.json",
        "schemaVersion": 1,
        "id": app_id,
        "name": "Dirty Dep Rollback",
        "kind": "web",
        "runtimes": {},
        "requiredSecrets": [],
        "setup": [
            { "cmd": "node", "args": ["setup.js"] }
        ],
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
            "title": "Dirty Dep Rollback"
        },
        "userdataPaths": ["data"],
        "source": {
            "type": "local",
            "importedAt": "2026-12-30T00:00:00Z"
        }
    }))
    .unwrap();

    let sandbox_dir = seed_app_sandbox(&root, app_id, "Dirty Dep Rollback", AppState::Draft, &manifest, true);
    let workspace = sandbox_dir.join("workspace");
    fs::write(workspace.join("package.json"), r#"{"name":"dirty","version":"1.0.0"}"#).unwrap();
    fs::write(
        workspace.join("setup.js"),
        "require('fs').writeFileSync('deps_synced.marker', 'ok');\n",
    )
    .unwrap();
    write_node_dev_server(&workspace, &pid_file, "<h1>DIRTY_OK</h1>");

    let engine = SnapshotEngine::new(sandbox_dir.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    let head = engine.commit_snapshot("clean head").unwrap();

    // Dirty package.json WITHOUT committing, then roll back to HEAD.
    fs::write(workspace.join("package.json"), r#"{"name":"dirty","version":"2.0.0-uncommitted"}"#).unwrap();

    let pipe = format!(r"\\.\pipe\fictild-m2-dirtyrb-{}", uuid::Uuid::new_v4());
    let mut daemon = spawn_daemon(&pipe, &root, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    let rb = client
        .call(
            "rollback_app_snapshot",
            json!({
                "app_id": app_id,
                "target_rev": head.rev,
                "restore_data": false
            }),
        )
        .await
        .unwrap();
    assert_eq!(rb["deps_synced"], true, "dirty package.json rollback must sync deps: {rb}");
    assert!(workspace.join("deps_synced.marker").is_file());
    assert_eq!(
        fs::read_to_string(workspace.join("package.json")).unwrap(),
        r#"{"name":"dirty","version":"1.0.0"}"#
    );

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}
