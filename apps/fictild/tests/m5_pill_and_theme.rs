use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use fictil_core::{AppKind, AppRecord, AppState, FictilManifest, FictilRoot, RegistryDb};
use fictil_host::{
    get_autostart_command_in_subkey, get_autostart_in_subkey, AUTOSTART_VALUE_NAME,
};
use fictil_ipc::IpcClient;
use fictil_window::warm_clay_fallback_tokens;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;
use windows::core::HSTRING;
use windows::Win32::System::Registry::{RegDeleteKeyW, RegDeleteTreeW, HKEY_CURRENT_USER};

const TINY_PNG_BYTES: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
    0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
    0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8,
    0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00,
    0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

const TINY_ICO_BYTES: &[u8] = &[0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x01, 0x01];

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

struct TestSubkeyGuard {
    subkey: String,
}

impl Drop for TestSubkeyGuard {
    fn drop(&mut self) {
        let wide = HSTRING::from(self.subkey.as_str());
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &wide);
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &wide);
            let parent = HSTRING::from(r"Software\FictilTest");
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &parent);
        }
    }
}

fn unique_pipe(tag: &str) -> String {
    format!(r"\\.\pipe\fictild-m5-{tag}-{}", Uuid::new_v4())
}

fn spawn_daemon(
    pipe: &str,
    fictil_root: Option<&Path>,
    local_app_data: &Path,
    autostart_subkey: Option<&str>,
    idle_secs: u64,
) -> DaemonGuard {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fictild"));
    cmd.env("LOCALAPPDATA", local_app_data)
        .args(["--pipe", pipe, "--idle-secs", &idle_secs.to_string()]);
    if let Some(root) = fictil_root {
        cmd.args(["--fictil-root", &root.to_string_lossy()]);
    }
    if let Some(subkey) = autostart_subkey {
        cmd.args(["--autostart-subkey", subkey]);
    }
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

fn make_web_manifest(app_id: &str, name: &str) -> FictilManifest {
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
    .unwrap()
}

fn seed_app(
    root_dir: &Path,
    app_id: &str,
    name: &str,
    state: AppState,
    with_node_server: bool,
) -> PathBuf {
    let fictil_root = FictilRoot::new(root_dir.to_path_buf()).unwrap();
    fictil_root.ensure_layout().unwrap();
    let sandbox_dir = fictil_root.try_sandbox_dir(app_id).unwrap();
    let workspace_dir = sandbox_dir.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();
    fs::create_dir_all(sandbox_dir.join("userdata")).unwrap();
    fs::create_dir_all(sandbox_dir.join(".fictil")).unwrap();

    let manifest = make_web_manifest(app_id, name);
    manifest
        .save(&sandbox_dir.join("fictil.manifest.json"))
        .unwrap();

    fs::write(
        sandbox_dir.join(".fictil").join("approved_start.json"),
        serde_json::to_vec_pretty(&json!({
            "cmd": manifest.start.cmd,
            "args": manifest.start.args,
            "cwd": ".",
        }))
        .unwrap(),
    )
    .unwrap();

    if with_node_server {
        fs::write(
            workspace_dir.join("server.js"),
            r#"const http = require('http');
const port = Number(process.argv[2]);
const server = http.createServer((req, res) => {
  res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
  res.end('<h1>M5_APP</h1>');
});
server.listen(port, '127.0.0.1');
"#,
        )
        .unwrap();
    }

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

async fn start_mock_openai_approval_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let _ = socket.read(&mut buf).await;
                let chunk1 = json!({
                    "id": "chatcmpl-m5-1",
                    "object": "chat.completion.chunk",
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "role": "assistant",
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_m5_approval",
                                "type": "function",
                                "function": {
                                    "name": "run_command",
                                    "arguments": "{\"cmd\":\"python\",\"args\":[\"helper.py\"]}"
                                }
                            }]
                        },
                        "finish_reason": Value::Null
                    }]
                });
                let chunk2 = json!({
                    "id": "chatcmpl-m5-1",
                    "object": "chat.completion.chunk",
                    "choices": [{
                        "index": 0,
                        "delta": {},
                        "finish_reason": "tool_calls"
                    }]
                });
                let sse_body = format!(
                    "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    chunk1, chunk2
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse_body}",
                    sse_body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.flush().await;
            });
        }
    });
    (format!("http://127.0.0.1:{port}/v1"), task)
}

fn write_custom_python_onboarding_fixture(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("server.py"),
        "print('hello')\n",
    )
    .unwrap();
    let manifest = json!({
        "$schema": "https://fictil.dev/schemas/manifest-v1.json",
        "schemaVersion": 1,
        "id": "m5-onboard-placeholder",
        "name": "M5 Onboard Fixture",
        "kind": "web",
        "runtimes": {},
        "requiredSecrets": [],
        "setup": [],
        "start": {
            "cmd": "python",
            "args": ["server.py", "{{PORT}}"],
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
            "title": "M5 Onboard Fixture"
        },
        "userdataPaths": ["data"],
        "source": {
            "type": "local",
            "importedAt": "2026-12-31T00:00:00Z"
        }
    });
    fs::write(
        dir.join("fictil.manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
}

#[tokio::test]
async fn theme_tokens_respect_theme_mode_and_refresh_rpc() {
    let tmp = tempfile::tempdir().unwrap();
    let local_app_data = tmp.path().join("LocalAppData");
    let root = tmp.path().join("Fictil");
    let pipe = unique_pipe("theme");
    let daemon = spawn_daemon(&pipe, None, &local_app_data, None, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;

    // Works even before fictil_root is configured.
    let initial = client.call("get_theme_tokens", json!({})).await.unwrap();
    assert_eq!(initial["mode"], "wallpaper_dynamic");
    assert!(
        initial["tokens"]["accentLight"]
            .as_str()
            .is_some_and(|s| s.starts_with('#')),
        "unexpected initial tokens: {initial}"
    );
    assert!(
        initial["tokens"]["accentDark"]
            .as_str()
            .is_some_and(|s| s.starts_with('#')),
        "unexpected initial tokens: {initial}"
    );

    let refreshed_unconfigured = client
        .call("refresh_wallpaper_theme", json!({}))
        .await
        .unwrap();
    assert_eq!(refreshed_unconfigured["mode"], "wallpaper_dynamic");
    assert!(refreshed_unconfigured["tokens"]["source"].is_string());

    // Configure fictil_root and switch to warm_clay.
    client
        .call("set_fictil_root", json!({ "root": root.to_string_lossy() }))
        .await
        .unwrap();
    client
        .call("update_settings", json!({ "themeMode": "warm_clay" }))
        .await
        .unwrap();

    let warm = client.call("get_theme_tokens", json!({})).await.unwrap();
    assert_eq!(warm["mode"], "warm_clay");
    assert_eq!(
        warm["tokens"],
        serde_json::to_value(warm_clay_fallback_tokens()).unwrap()
    );

    // Refresh updates cached wallpaper tokens while reporting current mode.
    let refreshed_warm = client
        .call("refresh_wallpaper_theme", json!({}))
        .await
        .unwrap();
    assert_eq!(refreshed_warm["mode"], "warm_clay");
    assert!(refreshed_warm["tokens"]["accentLight"]
        .as_str()
        .is_some_and(|s| s.starts_with('#')));

    // get_theme_tokens continues returning warm_clay palette while mode is warm_clay.
    let still_warm = client.call("get_theme_tokens", json!({})).await.unwrap();
    assert_eq!(still_warm["mode"], "warm_clay");
    assert_eq!(
        still_warm["tokens"],
        serde_json::to_value(warm_clay_fallback_tokens()).unwrap()
    );

    // Switching back to wallpaper_dynamic returns the refreshed cached tokens.
    client
        .call("update_settings", json!({ "themeMode": "wallpaper_dynamic" }))
        .await
        .unwrap();
    let dynamic_again = client.call("get_theme_tokens", json!({})).await.unwrap();
    assert_eq!(dynamic_again["mode"], "wallpaper_dynamic");
    assert_eq!(dynamic_again["tokens"], refreshed_warm["tokens"]);

    shutdown_daemon(client, daemon, daemon_pid).await;
}

#[tokio::test]
async fn pill_summary_aggregates_apps_icons_active_jobs_and_pending_approvals() {
    let tmp = tempfile::tempdir().unwrap();
    let local_app_data = tmp.path().join("LocalAppData");
    let root = tmp.path().join("Fictil");
    let fixture_dir = tmp.path().join("onboard_fixture");
    write_custom_python_onboarding_fixture(&fixture_dir);

    let (mock_base_url, mock_task) = start_mock_openai_approval_server().await;

    let pipe = unique_pipe("pill");
    let daemon = spawn_daemon(&pipe, None, &local_app_data, None, 25);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;

    // Unconfigured pill summary succeeds with fictil_root: null and empty arrays.
    let empty_summary = client.call("get_pill_summary", json!({})).await.unwrap();
    assert!(empty_summary["fictil_root"].is_null(), "got: {empty_summary}");
    assert_eq!(empty_summary["apps"], json!([]));
    assert_eq!(empty_summary["active_jobs"], json!([]));
    assert_eq!(empty_summary["pending_approvals"], json!([]));
    assert_eq!(empty_summary["running_count"], 0);
    assert_eq!(empty_summary["pending_approval_count"], 0);
    assert_eq!(empty_summary["theme_mode"], "wallpaper_dynamic");
    assert_eq!(empty_summary["pill_enabled"], true);
    assert_eq!(empty_summary["pill_auto_hide"], false);

    // Seed apps with PNG (preferred over ICO), ICO-only, and oversized PNG (>256 KiB).
    let sb_png = seed_app(&root, "app-png", "PNG App", AppState::Installed, true);
    fs::write(sb_png.join(".fictil").join("icon.png"), TINY_PNG_BYTES).unwrap();
    fs::write(sb_png.join(".fictil").join("icon.ico"), TINY_ICO_BYTES).unwrap();

    let sb_ico = seed_app(&root, "app-ico", "ICO App", AppState::Draft, false);
    fs::write(sb_ico.join(".fictil").join("icon.ico"), TINY_ICO_BYTES).unwrap();

    let sb_big = seed_app(&root, "app-big", "Big Icon App", AppState::Draft, false);
    let oversized = vec![0x89u8; 256 * 1024 + 1];
    fs::write(sb_big.join(".fictil").join("icon.png"), oversized).unwrap();

    client
        .call("set_fictil_root", json!({ "root": root.to_string_lossy() }))
        .await
        .unwrap();
    client
        .call(
            "update_settings",
            json!({
                "themeMode": "warm_clay",
                "pillEnabled": false,
                "pillAutoHide": true,
                "ai": {
                    "provider": "openai_compatible",
                    "model": "mock-model",
                    "baseUrl": mock_base_url
                }
            }),
        )
        .await
        .unwrap();

    // Mark app-png running using an alive PID (current test process).
    client
        .call(
            "register_running_app",
            json!({ "app_id": "app-png", "pid": std::process::id() }),
        )
        .await
        .unwrap();

    // Trigger Companion pending approval via mock OpenAI server.
    client
        .call("open_companion_session", json!({ "app_id": "app-png" }))
        .await
        .unwrap();
    client
        .call(
            "send_companion_message",
            json!({ "app_id": "app-png", "prompt": "Run helper script" }),
        )
        .await
        .unwrap();

    // Trigger Onboarding active job + pending approval via custom server.py fixture.
    let imported = client
        .call(
            "import_source",
            json!({
                "source_type": "local_dir",
                "path": fixture_dir.to_string_lossy(),
                "name": "M5 Onboard Fixture"
            }),
        )
        .await
        .unwrap();
    let job_id = imported["job_id"].as_str().unwrap().to_string();

    // Poll get_pill_summary until both onboarding and companion approvals appear.
    let start = Instant::now();
    let summary = loop {
        let s = client.call("get_pill_summary", json!({})).await.unwrap();
        let approvals = s["pending_approvals"].as_array().cloned().unwrap_or_default();
        let has_onboarding = approvals
            .iter()
            .any(|a| a["source"] == "onboarding" && a["job_id"] == job_id);
        let has_companion = approvals
            .iter()
            .any(|a| a["source"] == "companion" && a["app_id"] == "app-png");
        if has_onboarding && has_companion {
            break s;
        }
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "timed out waiting for both onboarding and companion pending approvals; last summary: {s}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    assert_eq!(summary["theme_mode"], "warm_clay");
    assert_eq!(summary["pill_enabled"], false);
    assert_eq!(summary["pill_auto_hide"], true);
    assert_eq!(summary["running_count"], 1);
    assert_eq!(summary["pending_approval_count"], 2);
    assert!(summary["fictil_root"].as_str().is_some());

    let apps = summary["apps"].as_array().unwrap();
    let app_png = apps.iter().find(|a| a["id"] == "app-png").unwrap();
    assert_eq!(app_png["running"], true);
    assert_eq!(
        app_png["icon_data_url"].as_str(),
        Some(format!("data:image/png;base64,{}", BASE64.encode(TINY_PNG_BYTES)).as_str())
    );

    let app_ico = apps.iter().find(|a| a["id"] == "app-ico").unwrap();
    assert_eq!(app_ico["running"], false);
    assert_eq!(
        app_ico["icon_data_url"].as_str(),
        Some(format!("data:image/x-icon;base64,{}", BASE64.encode(TINY_ICO_BYTES)).as_str())
    );

    let app_big = apps.iter().find(|a| a["id"] == "app-big").unwrap();
    assert!(
        app_big["icon_data_url"].is_null(),
        "oversized icon must be skipped as null, got: {app_big}"
    );

    let active_jobs = summary["active_jobs"].as_array().unwrap();
    assert!(active_jobs.iter().any(|j| j["job_id"] == job_id));

    let approvals = summary["pending_approvals"].as_array().unwrap();
    let comp = approvals
        .iter()
        .find(|a| a["source"] == "companion")
        .unwrap();
    assert!(comp["job_id"].is_null());
    assert_eq!(comp["app_id"], "app-png");
    assert!(comp["approval"]["id"].as_str().is_some());

    let onb = approvals
        .iter()
        .find(|a| a["source"] == "onboarding")
        .unwrap();
    assert_eq!(onb["job_id"], job_id);
    assert!(onb["approval"]["id"].as_str().is_some());

    // Cleanly cancel job and companion turn before shutdown.
    let _ = client
        .call("cancel_onboarding", json!({ "job_id": job_id }))
        .await;
    let _ = client
        .call("cancel_companion_turn", json!({ "app_id": "app-png" }))
        .await;
    mock_task.abort();
    shutdown_daemon(client, daemon, daemon_pid).await;
}

#[tokio::test]
async fn set_autostart_persists_settings_and_writes_isolated_hkcu_subkey() {
    let tmp = tempfile::tempdir().unwrap();
    let local_app_data = tmp.path().join("LocalAppData");
    let root = tmp.path().join("Fictil");
    let subkey = format!(r"Software\FictilTest\DaemonAutostart_{}", Uuid::new_v4());
    let _reg_guard = TestSubkeyGuard {
        subkey: subkey.clone(),
    };
    let pipe = unique_pipe("autostart");
    let daemon = spawn_daemon(&pipe, None, &local_app_data, Some(&subkey), 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;

    // Before fictil_root is configured, set_autostart must fail cleanly without touching registry.
    let err = client
        .call(
            "set_autostart",
            json!({
                "enabled": true,
                "studio_exe": r"C:\Program Files\Fictil\fictil-studio.exe"
            }),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("fictil_root"),
        "expected fictil_root error, got: {err}"
    );
    assert!(!get_autostart_in_subkey(&subkey, AUTOSTART_VALUE_NAME).unwrap());

    client
        .call("set_fictil_root", json!({ "root": root.to_string_lossy() }))
        .await
        .unwrap();

    // Enable autostart via isolated HKCU subkey.
    let enabled = client
        .call(
            "set_autostart",
            json!({
                "enabled": true,
                "studio_exe": r"C:\Program Files\Fictil\fictil-studio.exe"
            }),
        )
        .await
        .unwrap();
    assert_eq!(enabled["autostartEnabled"], true);
    assert!(get_autostart_in_subkey(&subkey, AUTOSTART_VALUE_NAME).unwrap());
    let settings_path = root.join("config").join("settings.json");
    let disk: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(disk["autostartEnabled"], true);

    // Failed registry write (invalid studio_exe) must NOT modify settings.json.
    let bad_err = client
        .call(
            "set_autostart",
            json!({
                "enabled": true,
                "studio_exe": "C:\\bad\"quote\\fictil-studio.exe"
            }),
        )
        .await
        .unwrap_err();
    assert!(!bad_err.to_string().is_empty());
    let disk_after_err: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(disk_after_err["autostartEnabled"], true);

    // update_settings must preserve autostartEnabled so settings.json cannot drift from HKCU.
    let updated = client
        .call(
            "update_settings",
            json!({ "autostartEnabled": false, "pillAutoHide": true }),
        )
        .await
        .unwrap();
    assert_eq!(updated["autostartEnabled"], true);
    assert_eq!(updated["pillAutoHide"], true);
    assert!(get_autostart_in_subkey(&subkey, AUTOSTART_VALUE_NAME).unwrap());

    // Disable autostart.
    let disabled = client
        .call("set_autostart", json!({ "enabled": false }))
        .await
        .unwrap();
    assert_eq!(disabled["autostartEnabled"], false);
    assert!(!get_autostart_in_subkey(&subkey, AUTOSTART_VALUE_NAME).unwrap());
    let disk_disabled: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(disk_disabled["autostartEnabled"], false);

    // update_settings cannot flip autostartEnabled back to true either.
    let preserved = client
        .call("update_settings", json!({ "autostartEnabled": true }))
        .await
        .unwrap();
    assert_eq!(preserved["autostartEnabled"], false);
    assert!(!get_autostart_in_subkey(&subkey, AUTOSTART_VALUE_NAME).unwrap());

    shutdown_daemon(client, daemon, daemon_pid).await;
}

#[tokio::test]
async fn set_autostart_rolls_back_registry_when_settings_save_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let local_app_data = tmp.path().join("LocalAppData");
    let root = tmp.path().join("Fictil");
    let subkey = format!(r"Software\FictilTest\DaemonRollback_{}", Uuid::new_v4());
    let _reg_guard = TestSubkeyGuard {
        subkey: subkey.clone(),
    };
    let pipe = unique_pipe("autostart-rb");
    let daemon = spawn_daemon(&pipe, None, &local_app_data, Some(&subkey), 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;

    client
        .call("set_fictil_root", json!({ "root": root.to_string_lossy() }))
        .await
        .unwrap();

    let settings_path = root.join("config").join("settings.json");

    // Case 1: false -> true with unwritable settings.json (replaced by a directory)
    // must return an error AND roll back the newly created HKCU value.
    fs::create_dir_all(&settings_path).unwrap();
    let err_enable = client
        .call(
            "set_autostart",
            json!({
                "enabled": true,
                "studio_exe": r"C:\Program Files\Fictil\fictil-studio.exe"
            }),
        )
        .await
        .unwrap_err();
    assert!(
        err_enable.to_string().contains("settings.json"),
        "expected settings.json save error, got: {err_enable}"
    );
    assert!(
        !get_autostart_in_subkey(&subkey, AUTOSTART_VALUE_NAME).unwrap(),
        "enable failure must roll back HKCU value to absent"
    );

    // Remove the blocking directory so enabling succeeds cleanly.
    fs::remove_dir(&settings_path).unwrap();
    let exe = r"C:\Program Files\Fictil\fictil-studio.exe";
    let enabled = client
        .call(
            "set_autostart",
            json!({ "enabled": true, "studio_exe": exe }),
        )
        .await
        .unwrap();
    assert_eq!(enabled["autostartEnabled"], true);
    let expected_cmd = format!("\"{exe}\" --minimized-to-pill");
    assert_eq!(
        get_autostart_command_in_subkey(&subkey, AUTOSTART_VALUE_NAME)
            .unwrap()
            .as_deref(),
        Some(expected_cmd.as_str())
    );

    // Case 2: true -> false (no studio_exe supplied) with unwritable settings.json
    // must return an error AND restore the exact previous HKCU command verbatim.
    fs::remove_file(&settings_path).unwrap();
    fs::create_dir_all(&settings_path).unwrap();
    let err_disable = client
        .call("set_autostart", json!({ "enabled": false }))
        .await
        .unwrap_err();
    assert!(
        err_disable.to_string().contains("settings.json"),
        "expected settings.json save error, got: {err_disable}"
    );
    assert_eq!(
        get_autostart_command_in_subkey(&subkey, AUTOSTART_VALUE_NAME)
            .unwrap()
            .as_deref(),
        Some(expected_cmd.as_str()),
        "disable failure must restore previous HKCU command verbatim"
    );

    fs::remove_dir(&settings_path).unwrap();
    shutdown_daemon(client, daemon, daemon_pid).await;
}

#[tokio::test]
async fn legacy_v01_settings_file_loads_with_v02_defaults_on_daemon_start() {
    let tmp = tempfile::tempdir().unwrap();
    let local_app_data = tmp.path().join("LocalAppData");
    let root = tmp.path().join("Fictil");
    let config_dir = root.join("config");
    fs::create_dir_all(&config_dir).unwrap();
    let v01_bom_settings = "\u{feff}{\n\
  \"language\": \"zh-CN\",\n\
  \"mirrorPreset\": \"china\",\n\
  \"mirrorConfig\": {},\n\
  \"ai\": {\n\
    \"provider\": \"openai_compatible\",\n\
    \"model\": \"gpt-4o-mini\",\n\
    \"baseUrl\": null\n\
  },\n\
  \"inheritSystemProxy\": true,\n\
  \"idleExitSecs\": 25,\n\
  \"trayKeepAlive\": false,\n\
  \"borderWidthPx\": 4,\n\
  \"borderVisible\": false\n\
}";
    fs::write(config_dir.join("settings.json"), v01_bom_settings).unwrap();

    let pipe = unique_pipe("legacy-v01");
    let daemon = spawn_daemon(&pipe, Some(&root), &local_app_data, None, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;

    let settings = client.call("get_settings", json!({})).await.unwrap();
    assert_eq!(settings["language"], "zh-CN");
    assert_eq!(settings["mirrorPreset"], "china");
    assert_eq!(settings["idleExitSecs"], 25);
    assert_eq!(settings["trayKeepAlive"], false);
    assert_eq!(settings["borderWidthPx"], 4);
    assert_eq!(settings["borderVisible"], false);
    assert_eq!(settings["themeMode"], "wallpaper_dynamic");
    assert_eq!(settings["pillEnabled"], true);
    assert_eq!(settings["pillAutoHide"], false);
    assert_eq!(settings["pillHotkey"], "Alt+Shift+K");
    assert_eq!(settings["autostartEnabled"], false);
    assert_eq!(settings["autoTileCompanion"], true);

    let summary = client.call("get_pill_summary", json!({})).await.unwrap();
    assert_eq!(summary["theme_mode"], "wallpaper_dynamic");
    assert_eq!(summary["pill_enabled"], true);
    assert_eq!(summary["pill_auto_hide"], false);

    shutdown_daemon(client, daemon, daemon_pid).await;
}

#[tokio::test]
async fn retry_onboarding_restarts_incomplete_app_and_rejects_ready_or_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let local_app_data = tmp.path().join("LocalAppData");
    let root = tmp.path().join("Fictil");
    let fictil_root = FictilRoot::new(root.clone()).unwrap();
    fictil_root.ensure_layout().unwrap();

    // Seed an incomplete (Importing) static-web sandbox on disk, simulating a prior failed onboarding.
    let app_id = "retryme01";
    let sandbox_dir = fictil_root.sandbox_dir(app_id);
    let workspace_dir = sandbox_dir.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();
    fs::write(workspace_dir.join("index.html"), "<h1>Retry OK</h1>").unwrap();
    fs::write(
        workspace_dir.join("serve.ps1"),
        "param([string]$Port)\n$l=[System.Net.HttpListener]::new()\n$l.Prefixes.Add(\"http://127.0.0.1:$Port/\")\n$l.Start()\nwhile($l.IsListening){$c=$l.GetContext();$b=[System.Text.Encoding]::UTF8.GetBytes('<h1>Retry OK</h1>');$c.Response.ContentLength64=$b.Length;$c.Response.OutputStream.Write($b,0,$b.Length);$c.Response.Close()}\n",
    )
    .unwrap();
    let mut manifest = make_web_manifest(app_id, "Retry Static App");
    manifest.start = fictil_core::ManifestCommand {
        cmd: "powershell".into(),
        args: vec![
            "-NoProfile".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-File".into(),
            "serve.ps1".into(),
            "{{PORT}}".into(),
        ],
        cwd: Some(".".into()),
        env: Default::default(),
    };
    fs::write(
        workspace_dir.join("fictil.manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    {
        let db = RegistryDb::open(&fictil_root.registry_path()).unwrap();
        db.upsert_app(&AppRecord {
            id: app_id.into(),
            sync_id: None,
            name: "Retry Static App".into(),
            state: AppState::Importing,
            kind: AppKind::Web,
            sandbox_path: sandbox_dir.clone(),
            shortcut_paths: vec![],
            installed_tag: None,
            created_at: "2026-12-31T00:00:00Z".into(),
            updated_at: "2026-12-31T00:00:00Z".into(),
        })
        .unwrap();
    }

    let pipe = unique_pipe("retry-onboarding");
    let daemon = spawn_daemon(&pipe, Some(&root), &local_app_data, None, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;

    // Missing app returns an error.
    let missing_err = client
        .call("retry_onboarding", json!({ "app_id": "nonexistent" }))
        .await
        .unwrap_err();
    assert!(missing_err.to_string().contains("not found"));

    // Incomplete app restarts onboarding in-place and reaches ready -> draft.
    let retried = client
        .call("retry_onboarding", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(retried["app_id"], app_id);
    let job_id = retried["job_id"].as_str().unwrap().to_string();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let final_snap = loop {
        let snap = client
            .call("get_onboarding_job", json!({ "job_id": job_id }))
            .await
            .unwrap();
        if let Some(approval_id) = snap["pending_approval"]["id"].as_str() {
            client
                .call(
                    "respond_approval",
                    json!({
                        "job_id": job_id,
                        "approval_id": approval_id,
                        "decision": "allow_once",
                    }),
                )
                .await
                .unwrap();
        }
        let phase = snap["phase"]["phase"].as_str().unwrap_or("");
        if matches!(phase, "ready" | "failed" | "cancelled" | "unsupported") {
            break snap;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for retry_onboarding job, last snapshot: {snap}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(
        final_snap["phase"]["phase"], "ready",
        "unexpected retry_onboarding snapshot: {final_snap}"
    );

    // Once transitioned to draft, retry_onboarding must reject the already-ready app.
    let already_ready_err = client
        .call("retry_onboarding", json!({ "app_id": app_id }))
        .await
        .unwrap_err();
    assert!(
        already_ready_err
            .to_string()
            .contains("does not need onboarding retry"),
        "unexpected error: {already_ready_err}"
    );

    shutdown_daemon(client, daemon, daemon_pid).await;
}

#[tokio::test]
async fn update_settings_clamps_custom_border_width_and_rejects_blank_hotkey() {
    let tmp = tempfile::tempdir().unwrap();
    let local_app_data = tmp.path().join("LocalAppData");
    let root = tmp.path().join("Fictil");
    let fictil_root = FictilRoot::new(root.clone()).unwrap();
    fictil_root.ensure_layout().unwrap();

    let pipe = unique_pipe("custom-hotkey-border");
    let daemon = spawn_daemon(&pipe, Some(&root), &local_app_data, None, 20);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;

    // Valid custom hotkey & widened border width (6px) persist cleanly.
    let updated = client
        .call(
            "update_settings",
            json!({ "pillHotkey": "  Ctrl+Alt+P  ", "borderWidthPx": 6 }),
        )
        .await
        .unwrap();
    assert_eq!(updated["pillHotkey"], "Ctrl+Alt+P");
    assert_eq!(updated["borderWidthPx"], 6);

    // Out-of-bounds border widths clamp into 1..=8.
    let clamped_high = client
        .call("update_settings", json!({ "borderWidthPx": 99 }))
        .await
        .unwrap();
    assert_eq!(clamped_high["borderWidthPx"], 8);

    let clamped_low = client
        .call("update_settings", json!({ "borderWidthPx": 0 }))
        .await
        .unwrap();
    assert_eq!(clamped_low["borderWidthPx"], 1);

    // Blank pillHotkey is rejected without mutating saved hotkey.
    let blank_err = client
        .call("update_settings", json!({ "pillHotkey": "   " }))
        .await
        .unwrap_err();
    assert!(
        blank_err.to_string().contains("pillHotkey must not be empty"),
        "unexpected blank hotkey error: {blank_err}"
    );
    let after = client.call("get_settings", json!({})).await.unwrap();
    assert_eq!(after["pillHotkey"], "Ctrl+Alt+P");

    shutdown_daemon(client, daemon, daemon_pid).await;
}
