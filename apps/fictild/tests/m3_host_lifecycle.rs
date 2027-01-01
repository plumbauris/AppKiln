use fictil_core::{AppRecord, AppState, FictilManifest, FictilRoot, RegistryDb, SecretStore};
use fictil_host::read_shortcut_info;
use fictil_ipc::{IpcClient, IpcError};
use fictil_snapshot::SnapshotEngine;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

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

fn launcher_exe_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fictild")).with_file_name("fictil-launcher.exe")
}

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

fn spawn_daemon(
    pipe: &str,
    root: &Path,
    desktop_dir: &Path,
    start_menu_dir: &Path,
    idle_secs: u64,
) -> DaemonGuard {
    let child = Command::new(env!("CARGO_BIN_EXE_fictild"))
        .args([
            "--pipe",
            pipe,
            "--fictil-root",
            &root.to_string_lossy(),
            "--shortcut-desktop-dir",
            &desktop_dir.to_string_lossy(),
            "--shortcut-start-menu-dir",
            &start_menu_dir.to_string_lossy(),
            "--idle-secs",
            &idle_secs.to_string(),
        ])
        .spawn()
        .unwrap();
    DaemonGuard { child }
}

fn gateway_client(gateway_port: u16) -> reqwest::Client {
    reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{gateway_port}")).unwrap())
        .build()
        .unwrap()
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

fn seed_web_app(
    root_dir: &Path,
    app_id: &str,
    name: &str,
    state: AppState,
    pid_file: Option<&Path>,
    commit_initial_snapshot: bool,
) -> (PathBuf, PathBuf, FictilManifest) {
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

    fs::write(workspace_dir.join("version.txt"), "v1").unwrap();
    fs::write(
        workspace_dir.join("build.js"),
        r#"const fs = require('fs');
const path = require('path');
const v = fs.readFileSync('version.txt', 'utf8').trim();
fs.mkdirSync('dist', { recursive: true });
fs.writeFileSync(path.join('dist', 'index.html'), '<h1>M3_STATIC_' + v + '</h1>');
"#,
    )
    .unwrap();

    let pid_write = match pid_file {
        Some(p) => {
            let lit = serde_json::to_string(&p.to_string_lossy().to_string()).unwrap();
            format!("fs.writeFileSync({lit}, String(process.pid));")
        }
        None => String::new(),
    };
    let server_js = format!(
        r#"const fs = require('fs');
const http = require('http');
const port = Number(process.argv[2]);
{pid_write}
const server = http.createServer((req, res) => {{
  if (req.url === '/byok-info') {{
    res.writeHead(200, {{ 'Content-Type': 'application/json' }});
    res.end(JSON.stringify({{
      base_url: process.env.OPENAI_BASE_URL || '',
      token: process.env.OPENAI_API_KEY || ''
    }}));
    return;
  }}
  res.writeHead(200, {{ 'Content-Type': 'text/html; charset=utf-8' }});
  res.end('<h1>M3_DEV_SERVER</h1>');
}});
server.listen(port, '127.0.0.1');
"#
    );
    fs::write(workspace_dir.join("server.js"), server_js).unwrap();

    if commit_initial_snapshot {
        let engine = SnapshotEngine::new(sandbox_dir.clone(), PathBuf::from("git"));
        engine.init_or_sync(&manifest).unwrap();
        engine.commit_snapshot("Initial v1 snapshot").unwrap();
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
        installed_tag: (state == AppState::Installed).then(|| "v1".to_string()),
        created_at: now.clone(),
        updated_at: now,
    })
    .unwrap();

    (sandbox_dir, workspace_dir, manifest)
}

fn list_lnk_files(dir: &Path) -> Vec<PathBuf> {
    if !dir.is_dir() {
        return Vec::new();
    }
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        })
        .collect()
}

fn normalize_path_cmp(p: &Path) -> String {
    fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .to_lowercase()
}

async fn start_mock_openai_upstream() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let _ = socket.read(&mut buf).await;
                let body = r#"{"ok":true}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), task)
}

#[tokio::test]
async fn install_app_validates_static_build_tags_v1_creates_icon_and_shortcuts_and_launches_via_launcher()
{
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let tmp_desktop = tmp.path().join("Desktop");
    let tmp_start_menu = tmp.path().join("StartMenuFictil");
    fs::create_dir_all(&tmp_desktop).unwrap();
    fs::create_dir_all(&tmp_start_menu).unwrap();
    let pid_file = tmp.path().join("m3web_dev.pid");

    let (sandbox_dir, workspace_dir, _manifest) =
        seed_web_app(&root, "m3web", "M3 Web", AppState::Draft, Some(&pid_file), true);
    let initial_engine = SnapshotEngine::new(sandbox_dir.clone(), PathBuf::from("git"));
    let v1_rev = initial_engine.list_snapshots().unwrap()[0].rev.clone();

    let pipe = format!(r"\\.\pipe\fictild-m3-install-{}", uuid::Uuid::new_v4());
    let daemon = spawn_daemon(&pipe, &root, &tmp_desktop, &tmp_start_menu, 3);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    let gateway_port = status["gateway_port"].as_u64().unwrap() as u16;
    let http = gateway_client(gateway_port);

    // Install with both Desktop and Start Menu shortcuts.
    let installed = client
        .call(
            "install_app",
            json!({
                "app_id": "m3web",
                "create_desktop_shortcut": true,
                "create_start_menu_shortcut": true,
            }),
        )
        .await
        .unwrap();

    assert_eq!(installed["app"]["state"], "installed", "got: {installed}");
    assert_eq!(installed["installed_tag"], "v1");
    assert_eq!(installed["tag_created"], true);
    assert_eq!(installed["static_built"], true);
    let icon_path = PathBuf::from(installed["icon_path"].as_str().unwrap());
    let expected_icon = sandbox_dir.join(".fictil").join("icon.ico");
    assert!(expected_icon.is_file(), "icon.ico missing: {}", expected_icon.display());
    assert_eq!(normalize_path_cmp(&icon_path), normalize_path_cmp(&expected_icon));

    let shortcut_paths: Vec<PathBuf> = installed["shortcut_paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| PathBuf::from(v.as_str().unwrap()))
        .collect();
    assert_eq!(shortcut_paths.len(), 2, "expected 2 shortcuts: {installed}");
    let desktop_lnks = list_lnk_files(&tmp_desktop);
    let start_menu_lnks = list_lnk_files(&tmp_start_menu);
    assert_eq!(desktop_lnks.len(), 1);
    assert_eq!(start_menu_lnks.len(), 1);

    let launcher_exe = launcher_exe_path();
    assert!(
        launcher_exe.is_file(),
        "run `cargo build --bins` so fictil-launcher.exe exists at {}",
        launcher_exe.display()
    );
    for lnk in [&desktop_lnks[0], &start_menu_lnks[0]] {
        let info = read_shortcut_info(lnk).unwrap();
        assert_eq!(
            normalize_path_cmp(&info.target_path),
            normalize_path_cmp(&launcher_exe),
            "shortcut target mismatch for {}",
            lnk.display()
        );
        assert_eq!(info.arguments.trim(), "--app m3web");
        assert_eq!(info.aumid.as_deref(), Some("Fictil.App.m3web"));
    }

    // Edit workspace & commit v2, then update shortcuts: desktop off, start menu on.
    fs::write(workspace_dir.join("version.txt"), "v2").unwrap();
    let v2_snap = initial_engine.commit_snapshot("v2 change").unwrap();
    assert_ne!(v2_snap.rev, v1_rev);

    let updated = client
        .call(
            "update_app_shortcuts",
            json!({
                "app_id": "m3web",
                "create_desktop_shortcut": false,
                "create_start_menu_shortcut": true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(list_lnk_files(&tmp_desktop).len(), 0, "desktop .lnk should be removed");
    assert_eq!(list_lnk_files(&tmp_start_menu).len(), 1, "start menu .lnk should remain");
    assert_eq!(updated["removed_shortcuts"].as_array().unwrap().len(), 1);
    assert_eq!(updated["shortcut_paths"].as_array().unwrap().len(), 1);

    // Ensure v1 tag still points to v1 (NOT v2).
    let snaps = initial_engine.list_snapshots().unwrap();
    let v1_entry = snaps.iter().find(|s| s.rev == v1_rev).unwrap();
    let v2_entry = snaps.iter().find(|s| s.rev == v2_snap.rev).unwrap();
    assert!(v1_entry.tags.contains(&"v1".to_string()), "v1 tag lost: {snaps:?}");
    assert!(!v2_entry.tags.contains(&"v1".to_string()), "v1 tag moved to v2: {snaps:?}");

    // Launch via real fictil-launcher.exe --app m3web --pipe <pipe> --no-ui.
    let out1 = Command::new(&launcher_exe)
        .args(["--app", "m3web", "--pipe", &pipe, "--no-ui"])
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "first launcher call failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(!pid_file.exists(), "installed web app must serve static_dist with zero dev server");
    let body = http
        .get("http://m3web.fictil.local/")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("M3_STATIC_v1"), "unexpected static body: {body}");

    // Second invocation must reuse the running app cleanly.
    let out2 = Command::new(&launcher_exe)
        .args(["--app", "m3web", "--pipe", &pipe, "--no-ui"])
        .output()
        .unwrap();
    assert!(
        out2.status.success(),
        "second launcher call failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(!pid_file.exists(), "second launcher call must not spawn dev server");
    let status_after = client.call("get_status", json!({})).await.unwrap();
    assert!(status_after["running_apps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "m3web"));

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(5)).await);
    daemon.wait_and_cleanup();
}

#[tokio::test]
async fn install_app_aborts_cleanly_on_static_build_failure_without_creating_shortcuts() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let tmp_desktop = tmp.path().join("Desktop");
    let tmp_start_menu = tmp.path().join("StartMenuFictil");
    fs::create_dir_all(&tmp_desktop).unwrap();
    fs::create_dir_all(&tmp_start_menu).unwrap();

    let (sandbox_dir, workspace_dir, _manifest) =
        seed_web_app(&root, "failweb", "Fail Web", AppState::Draft, None, true);
    let fictil_root = FictilRoot::new(root.clone()).unwrap();
    let secret = "sk-m3-super-secret-build-token-9988";
    SecretStore::set_secret(&fictil_root.try_app_secrets_path("failweb").unwrap(), "API_TOKEN", secret)
        .unwrap();
    fs::write(
        workspace_dir.join("build.js"),
        "console.error('build failed with token=' + process.env.API_TOKEN); process.exit(1);\n",
    )
    .unwrap();

    let pipe = format!(r"\\.\pipe\fictild-m3-fail-{}", uuid::Uuid::new_v4());
    let daemon = spawn_daemon(&pipe, &root, &tmp_desktop, &tmp_start_menu, 3);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    let err = client
        .call(
            "install_app",
            json!({
                "app_id": "failweb",
                "create_desktop_shortcut": true,
                "create_start_menu_shortcut": true,
            }),
        )
        .await
        .unwrap_err();
    let err_text = err.to_string();
    assert!(
        err_text.contains("[REDACTED_SECRET]"),
        "expected redacted secret placeholder, got: {err_text}"
    );
    assert!(
        !err_text.contains(secret),
        "raw secret leaked in install_app error: {err_text}"
    );

    let db = RegistryDb::open(&fictil_root.registry_path()).unwrap();
    let rec = db.get_app("failweb").unwrap().unwrap();
    assert_eq!(rec.state, AppState::Draft);
    assert!(rec.shortcut_paths.is_empty());
    assert!(rec.installed_tag.is_none());
    assert!(list_lnk_files(&tmp_desktop).is_empty());
    assert!(list_lnk_files(&tmp_start_menu).is_empty());
    assert!(
        !sandbox_dir.join("workspace").join("dist").exists(),
        "dist should not exist after failed build"
    );

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(5)).await);
    daemon.wait_and_cleanup();
}

#[tokio::test]
async fn uninstall_app_achieves_zero_residue_and_cleans_shortcuts_secrets_and_sandbox() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let tmp_desktop = tmp.path().join("Desktop");
    let tmp_start_menu = tmp.path().join("StartMenuFictil");
    fs::create_dir_all(&tmp_desktop).unwrap();
    fs::create_dir_all(&tmp_start_menu).unwrap();
    let pid_file = tmp.path().join("uninstall_dev.pid");

    let (sandbox_dir, _workspace_dir, _manifest) =
        seed_web_app(&root, "m3web", "M3 Web", AppState::Draft, Some(&pid_file), true);
    fs::write(sandbox_dir.join("userdata").join("state.json"), r#"{"ok":true}"#).unwrap();

    let (mock_url, mock_task) = start_mock_openai_upstream().await;
    let pipe = format!(r"\\.\pipe\fictild-m3-uninstall-{}", uuid::Uuid::new_v4());
    let daemon = spawn_daemon(&pipe, &root, &tmp_desktop, &tmp_start_menu, 3);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    let gateway_port = status["gateway_port"].as_u64().unwrap() as u16;
    let http = gateway_client(gateway_port);

    client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "provider": "openai_compatible",
                    "baseUrl": mock_url,
                    "model": "mock-model"
                }
            }),
        )
        .await
        .unwrap();
    client
        .call(
            "set_secret",
            json!({
                "key": "OPENAI_API_KEY",
                "value": "sk-global-m3-key-12345"
            }),
        )
        .await
        .unwrap();
    client
        .call(
            "submit_app_secrets",
            json!({
                "app_id": "m3web",
                "secrets": { "APP_TOKEN": "app-secret-m3-67890" },
                "enable_byok_proxy": true,
            }),
        )
        .await
        .unwrap();

    // Launch in Draft mode first to capture the live BYOK token/base_url from env.
    client
        .call("launch_app", json!({ "app_id": "m3web", "open_window": false }))
        .await
        .unwrap();
    let dev_pid: u32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    assert!(fictil_sandbox::is_pid_alive(dev_pid));

    let byok_info: Value = http
        .get("http://m3web.fictil.local/byok-info")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let byok_base = byok_info["base_url"].as_str().unwrap().to_string();
    let byok_token = byok_info["token"].as_str().unwrap().to_string();
    assert!(byok_token.starts_with("fictil-tok-"), "unexpected BYOK token: {byok_token}");

    let direct_http = reqwest::Client::new();
    let probe_before = direct_http
        .post(format!("{byok_base}/chat/completions"))
        .bearer_auth(&byok_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(probe_before.status().as_u16(), 200);

    // Install with both shortcuts (also verifies seamless DevServer -> StaticDist switch).
    let installed = client
        .call(
            "install_app",
            json!({
                "app_id": "m3web",
                "create_desktop_shortcut": true,
                "create_start_menu_shortcut": true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(installed["app"]["state"], "installed");
    assert!(wait_for_pid_exit(dev_pid, Duration::from_secs(4)).await);

    // Launch installed app with runner window so webview2/ is created too.
    let launched = client
        .call("launch_app", json!({ "app_id": "m3web", "open_window": true }))
        .await
        .unwrap();
    assert_eq!(launched["serve_mode"], "static_dist");
    let runner_pid = launched["runner_pid"].as_u64().unwrap() as u32;
    assert!(fictil_sandbox::is_pid_alive(runner_pid));
    assert!(sandbox_dir.join(".fictil").join("secrets.dpapi").is_file());
    assert!(sandbox_dir.join("webview2").is_dir());
    assert_eq!(list_lnk_files(&tmp_desktop).len(), 1);
    assert_eq!(list_lnk_files(&tmp_start_menu).len(), 1);

    // Uninstall and verify zero residue.
    let uninstalled = client
        .call("uninstall_app", json!({ "app_id": "m3web" }))
        .await
        .unwrap();
    assert_eq!(uninstalled["ok"], true);
    assert_eq!(uninstalled["app_id"], "m3web");
    assert_eq!(uninstalled["removed_shortcuts"].as_array().unwrap().len(), 2);
    assert!(
        uninstalled["reclaimed_bytes"].as_u64().unwrap() > 0,
        "expected reclaimed_bytes > 0: {uninstalled}"
    );

    assert!(wait_for_pid_exit(runner_pid, Duration::from_secs(4)).await);
    assert!(!fictil_sandbox::is_pid_alive(dev_pid));
    assert!(list_lnk_files(&tmp_desktop).is_empty());
    assert!(list_lnk_files(&tmp_start_menu).is_empty());
    assert!(!sandbox_dir.exists(), "sandbox survived uninstall_app: {}", sandbox_dir.display());

    let probe_after = direct_http
        .post(format!("{byok_base}/chat/completions"))
        .bearer_auth(&byok_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(probe_after.status().as_u16(), 401, "BYOK token stayed valid after uninstall");

    let apps = client.call("list_apps", json!({})).await.unwrap();
    assert!(
        !apps["apps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == "m3web"),
        "m3web remained in list_apps: {apps}"
    );

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(5)).await);
    daemon.wait_and_cleanup();
    mock_task.abort();
}

#[tokio::test]
async fn uninstalling_state_blocks_launch_and_install_and_recovers_idempotently() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let tmp_desktop = tmp.path().join("Desktop");
    let tmp_start_menu = tmp.path().join("StartMenuFictil");
    fs::create_dir_all(&tmp_desktop).unwrap();
    fs::create_dir_all(&tmp_start_menu).unwrap();

    let fictil_root = FictilRoot::new(root.clone()).unwrap();
    fictil_root.ensure_layout().unwrap();
    let sandbox_dir = fictil_root.try_sandbox_dir("half-gone").unwrap();
    fs::create_dir_all(&sandbox_dir).unwrap();
    fs::write(sandbox_dir.join("leftover.tmp"), b"partial").unwrap();

    let stale_lnk = tmp_desktop.join("Half Gone.lnk");
    fs::write(&stale_lnk, b"stale-lnk-placeholder").unwrap();

    let db = RegistryDb::open(&fictil_root.registry_path()).unwrap();
    let now = "2026-12-30T00:00:00Z".to_string();
    db.upsert_app(&AppRecord {
        id: "half-gone".to_string(),
        sync_id: None,
        name: "Half Gone".to_string(),
        state: AppState::Uninstalling,
        kind: fictil_core::AppKind::Web,
        sandbox_path: sandbox_dir.clone(),
        shortcut_paths: vec![stale_lnk.to_string_lossy().into_owned()],
        installed_tag: Some("v1".to_string()),
        created_at: now.clone(),
        updated_at: now,
    })
    .unwrap();

    let pipe = format!(r"\\.\pipe\fictild-m3-uninst-{}", uuid::Uuid::new_v4());
    let daemon = spawn_daemon(&pipe, &root, &tmp_desktop, &tmp_start_menu, 3);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    for (method, params) in [
        ("launch_app", json!({ "app_id": "half-gone", "open_window": false })),
        ("install_app", json!({ "app_id": "half-gone" })),
        (
            "update_app_shortcuts",
            json!({
                "app_id": "half-gone",
                "create_desktop_shortcut": true,
                "create_start_menu_shortcut": false
            }),
        ),
    ] {
        let err = client.call(method, params).await.unwrap_err();
        match err {
            IpcError::Rpc(rpc_err) => {
                assert_eq!(rpc_err.code, -32600, "{method} returned unexpected code: {rpc_err}");
            }
            other => panic!("{method} returned non-RPC error: {other}"),
        }
    }

    let res = client
        .call("uninstall_app", json!({ "app_id": "half-gone" }))
        .await
        .unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["app_id"], "half-gone");
    assert!(!stale_lnk.exists(), "stale shortcut was not removed");
    assert!(!sandbox_dir.exists(), "partial sandbox dir was not removed");
    assert!(res["reclaimed_bytes"].as_u64().unwrap() >= 7);

    let apps = client.call("list_apps", json!({})).await.unwrap();
    assert!(apps["apps"].as_array().unwrap().is_empty());

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(5)).await);
    daemon.wait_and_cleanup();
}

#[tokio::test]
async fn storage_usage_and_disk_saver_report_and_prune_safely_skipping_running_app() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let tmp_desktop = tmp.path().join("Desktop");
    let tmp_start_menu = tmp.path().join("StartMenuFictil");
    fs::create_dir_all(&tmp_desktop).unwrap();
    fs::create_dir_all(&tmp_start_menu).unwrap();

    let (stopped_sandbox, _, _) =
        seed_web_app(&root, "stopped-app", "Stopped App", AppState::Draft, None, false);
    let (live_sandbox, _, _) =
        seed_web_app(&root, "live-app", "Live App", AppState::Draft, None, false);

    let fictil_root = FictilRoot::new(root.clone()).unwrap();
    fs::create_dir_all(fictil_root.temp_dir()).unwrap();
    let junk_bin = fictil_root.temp_dir().join("junk.bin");
    fs::write(&junk_bin, vec![0xABu8; 16 * 1024]).unwrap();

    fs::create_dir_all(stopped_sandbox.join("temp")).unwrap();
    let old_bin = stopped_sandbox.join("temp").join("old.bin");
    fs::write(&old_bin, vec![0xCDu8; 4 * 1024]).unwrap();

    fs::create_dir_all(live_sandbox.join("temp")).unwrap();
    let live_bin = live_sandbox.join("temp").join("live.bin");
    fs::write(&live_bin, vec![0xEFu8; 4 * 1024]).unwrap();

    let pipe = format!(r"\\.\pipe\fictild-m3-saver-{}", uuid::Uuid::new_v4());
    let daemon = spawn_daemon(&pipe, &root, &tmp_desktop, &tmp_start_menu, 3);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    client
        .call("launch_app", json!({ "app_id": "live-app", "open_window": false }))
        .await
        .unwrap();

    let usage = client.call("get_storage_usage", json!({})).await.unwrap();
    assert!(usage["total_bytes"].as_u64().unwrap() >= 24 * 1024, "usage: {usage}");
    assert!(usage["temp_bytes"].as_u64().unwrap() >= 24 * 1024, "usage: {usage}");
    let per_app = usage["per_app_bytes"].as_array().unwrap();
    assert_eq!(per_app.len(), 2, "per_app_bytes: {usage}");

    let report = client.call("run_disk_saver", json!({})).await.unwrap();
    assert!(
        report["reclaimed_bytes"].as_u64().unwrap() >= 16 * 1024,
        "report: {report}"
    );
    assert!(!junk_bin.exists(), "junk.bin should be deleted");
    assert!(!old_bin.exists(), "stopped app old.bin should be deleted");
    assert!(live_bin.exists(), "running app live.bin must be preserved");

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(5)).await);
    daemon.wait_and_cleanup();
}

fn read_git_blob_at_rev(sandbox_dir: &Path, rev: &str, rel_path: &str) -> String {
    let out = Command::new("git")
        .args([
            format!("--git-dir={}", sandbox_dir.join(".fictil/history.git").display()),
            "show".to_string(),
            format!("{rev}:{rel_path}"),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git show {rev}:{rel_path} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[tokio::test]
async fn install_app_commits_uncommitted_edits_into_v1_and_reinstall_preserves_original_v1() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let tmp_desktop = tmp.path().join("Desktop");
    let tmp_start_menu = tmp.path().join("StartMenuFictil");
    fs::create_dir_all(&tmp_desktop).unwrap();
    fs::create_dir_all(&tmp_start_menu).unwrap();

    let (sandbox_dir, workspace_dir, _manifest) =
        seed_web_app(&root, "dirtyweb", "Dirty Web", AppState::Draft, None, true);
    let engine = SnapshotEngine::new(sandbox_dir.clone(), PathBuf::from("git"));
    let initial_rev = engine.list_snapshots().unwrap()[0].rev.clone();

    // Dirty edit AFTER initial commit and BEFORE first install_app.
    fs::write(workspace_dir.join("version.txt"), "v1-dirty").unwrap();

    let pipe = format!(r"\\.\pipe\fictild-m3-dirty-{}", uuid::Uuid::new_v4());
    let daemon = spawn_daemon(&pipe, &root, &tmp_desktop, &tmp_start_menu, 3);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    let first = client
        .call(
            "install_app",
            json!({
                "app_id": "dirtyweb",
                "create_desktop_shortcut": false,
                "create_start_menu_shortcut": false,
            }),
        )
        .await
        .unwrap();
    assert_eq!(first["tag_created"], true);
    assert_eq!(first["installed_tag"], "v1");

    let snaps_after_first = engine.list_snapshots().unwrap();
    let v1_snap = snaps_after_first
        .iter()
        .find(|s| s.tags.contains(&"v1".to_string()))
        .expect("v1 tag must exist after first install_app");
    assert_ne!(v1_snap.rev, initial_rev, "v1 must capture the uncommitted edit commit");
    assert_eq!(
        read_git_blob_at_rev(&sandbox_dir, &v1_snap.rev, "version.txt"),
        "v1-dirty"
    );

    // Subsequent dirty edit + second install_app must preserve the original v1 tag.
    fs::write(workspace_dir.join("version.txt"), "v2-later").unwrap();
    let second = client
        .call(
            "install_app",
            json!({
                "app_id": "dirtyweb",
                "create_desktop_shortcut": false,
                "create_start_menu_shortcut": false,
            }),
        )
        .await
        .unwrap();
    assert_eq!(second["tag_created"], false);

    let snaps_after_second = engine.list_snapshots().unwrap();
    let v1_after_second = snaps_after_second
        .iter()
        .find(|s| s.tags.contains(&"v1".to_string()))
        .expect("v1 tag must remain after second install_app");
    assert_eq!(v1_after_second.rev, v1_snap.rev, "v1 tag must not move on reinstall");
    assert_eq!(
        read_git_blob_at_rev(&sandbox_dir, &v1_after_second.rev, "version.txt"),
        "v1-dirty"
    );
    assert_eq!(
        read_git_blob_at_rev(&sandbox_dir, "HEAD", "version.txt"),
        "v2-later"
    );

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(5)).await);
    daemon.wait_and_cleanup();
}

#[cfg(windows)]
#[tokio::test]
async fn uninstall_app_unlinks_junction_sandbox_without_touching_external_target() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let tmp_desktop = tmp.path().join("Desktop");
    let tmp_start_menu = tmp.path().join("StartMenuFictil");
    let external = tmp.path().join("external-target");
    fs::create_dir_all(&tmp_desktop).unwrap();
    fs::create_dir_all(&tmp_start_menu).unwrap();
    fs::create_dir_all(&external).unwrap();

    let external_file = external.join("protected.txt");
    fs::write(&external_file, b"do-not-touch").unwrap();
    let mut perms = fs::metadata(&external_file).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&external_file, perms).unwrap();

    let fictil_root = FictilRoot::new(root.clone()).unwrap();
    fictil_root.ensure_layout().unwrap();
    let sandbox_dir = fictil_root.try_sandbox_dir("junc-app").unwrap();

    let status = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &sandbox_dir.to_string_lossy(),
            &external.to_string_lossy(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J failed");

    let db = RegistryDb::open(&fictil_root.registry_path()).unwrap();
    let now = "2026-12-30T00:00:00Z".to_string();
    db.upsert_app(&AppRecord {
        id: "junc-app".to_string(),
        sync_id: None,
        name: "Junction App".to_string(),
        state: AppState::Installed,
        kind: fictil_core::AppKind::Web,
        sandbox_path: sandbox_dir.clone(),
        shortcut_paths: vec![],
        installed_tag: Some("v1".to_string()),
        created_at: now.clone(),
        updated_at: now,
    })
    .unwrap();

    let pipe = format!(r"\\.\pipe\fictild-m3-junc-{}", uuid::Uuid::new_v4());
    let daemon = spawn_daemon(&pipe, &root, &tmp_desktop, &tmp_start_menu, 3);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    let res = client
        .call("uninstall_app", json!({ "app_id": "junc-app" }))
        .await
        .unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["reclaimed_bytes"], 0);
    assert!(
        fs::symlink_metadata(&sandbox_dir).is_err(),
        "junction link should be unlinked"
    );
    assert!(external_file.is_file(), "external target file was deleted!");
    assert_eq!(fs::read(&external_file).unwrap(), b"do-not-touch");
    assert!(
        fs::metadata(&external_file).unwrap().permissions().readonly(),
        "readonly attribute on external target file was cleared!"
    );

    // Clear readonly so tempdir cleanup succeeds cleanly.
    let mut cleanup_perms = fs::metadata(&external_file).unwrap().permissions();
    cleanup_perms.set_readonly(false);
    let _ = fs::set_permissions(&external_file, cleanup_perms);

    let apps = client.call("list_apps", json!({})).await.unwrap();
    assert!(apps["apps"].as_array().unwrap().is_empty());

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(5)).await);
    daemon.wait_and_cleanup();
}

#[tokio::test]
async fn concurrent_install_app_for_same_display_name_creates_distinct_shortcuts_without_clobbering()
{
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let tmp_desktop = tmp.path().join("Desktop");
    let tmp_start_menu = tmp.path().join("StartMenuFictil");
    fs::create_dir_all(&tmp_desktop).unwrap();
    fs::create_dir_all(&tmp_start_menu).unwrap();

    seed_web_app(&root, "same-one", "Shared Name", AppState::Draft, None, true);
    seed_web_app(&root, "same-two", "Shared Name", AppState::Draft, None, true);

    let pipe = format!(r"\\.\pipe\fictild-m3-same-name-{}", uuid::Uuid::new_v4());
    let daemon = spawn_daemon(&pipe, &root, &tmp_desktop, &tmp_start_menu, 3);
    let mut client1 = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let mut client2 = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let daemon_pid = client1.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    let req1 = client1.call(
        "install_app",
        json!({
            "app_id": "same-one",
            "create_desktop_shortcut": true,
            "create_start_menu_shortcut": true,
        }),
    );
    let req2 = client2.call(
        "install_app",
        json!({
            "app_id": "same-two",
            "create_desktop_shortcut": true,
            "create_start_menu_shortcut": true,
        }),
    );
    let (res1, res2) = tokio::try_join!(req1, req2).unwrap();

    let desktop_lnks = list_lnk_files(&tmp_desktop);
    let start_menu_lnks = list_lnk_files(&tmp_start_menu);
    assert_eq!(desktop_lnks.len(), 2, "expected 2 desktop .lnk files: {desktop_lnks:?}");
    assert_eq!(start_menu_lnks.len(), 2, "expected 2 start menu .lnk files: {start_menu_lnks:?}");

    let mut desktop_args: Vec<String> = desktop_lnks
        .iter()
        .map(|p| read_shortcut_info(p).unwrap().arguments.trim().to_string())
        .collect();
    desktop_args.sort();
    assert_eq!(desktop_args, vec!["--app same-one", "--app same-two"]);

    let mut start_args: Vec<String> = start_menu_lnks
        .iter()
        .map(|p| read_shortcut_info(p).unwrap().arguments.trim().to_string())
        .collect();
    start_args.sort();
    assert_eq!(start_args, vec!["--app same-one", "--app same-two"]);

    let mut p1: Vec<String> = res1["shortcut_paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_lowercase())
        .collect();
    let mut p2: Vec<String> = res2["shortcut_paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_lowercase())
        .collect();
    p1.sort();
    p2.sort();
    assert_eq!(p1.len(), 2);
    assert_eq!(p2.len(), 2);
    assert!(p1.iter().all(|p| !p2.contains(p)), "shortcut_paths overlapped: {p1:?} vs {p2:?}");

    let apps = client1.call("list_apps", json!({})).await.unwrap();
    let app_list = apps["apps"].as_array().unwrap();
    for (id, expected) in [("same-one", p1), ("same-two", p2)] {
        let rec = app_list.iter().find(|a| a["id"] == id).unwrap();
        let mut stored: Vec<String> = rec["shortcutPaths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_lowercase())
            .collect();
        stored.sort();
        assert_eq!(stored, expected, "registry shortcut_paths mismatch for {id}");
    }

    client1.call("shutdown", json!({})).await.unwrap();
    drop(client1);
    drop(client2);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(5)).await);
    daemon.wait_and_cleanup();
}

#[tokio::test]
async fn run_disk_saver_rejects_overlap_with_active_install_build() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let tmp_desktop = tmp.path().join("Desktop");
    let tmp_start_menu = tmp.path().join("StartMenuFictil");
    fs::create_dir_all(&tmp_desktop).unwrap();
    fs::create_dir_all(&tmp_start_menu).unwrap();

    let (_sandbox_dir, workspace_dir, _manifest) =
        seed_web_app(&root, "slowbuild", "Slow Build", AppState::Draft, None, true);
    let started_flag = tmp.path().join("build_started.flag");
    let release_flag = tmp.path().join("build_release.flag");
    let started_lit = serde_json::to_string(&started_flag.to_string_lossy().to_string()).unwrap();
    let release_lit = serde_json::to_string(&release_flag.to_string_lossy().to_string()).unwrap();
    fs::write(
        workspace_dir.join("build.js"),
        format!(
            r#"const fs = require('fs');
fs.writeFileSync({started_lit}, '1');
const deadline = Date.now() + 8000;
while (!fs.existsSync({release_lit}) && Date.now() < deadline) {{
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 50);
}}
fs.mkdirSync('dist', {{ recursive: true }});
fs.writeFileSync('dist/index.html', '<h1>SLOW_OK</h1>');
"#
        ),
    )
    .unwrap();

    let pipe = format!(r"\\.\pipe\fictild-m3-saver-overlap-{}", uuid::Uuid::new_v4());
    let daemon = spawn_daemon(&pipe, &root, &tmp_desktop, &tmp_start_menu, 3);
    let mut client1 = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let mut client2 = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let daemon_pid = client1.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    let install_task = tokio::spawn(async move {
        client1
            .call(
                "install_app",
                json!({
                    "app_id": "slowbuild",
                    "create_desktop_shortcut": false,
                    "create_start_menu_shortcut": false,
                }),
            )
            .await
            .map(|res| (client1, res))
    });

    let wait_deadline = Instant::now() + Duration::from_secs(8);
    while !started_flag.exists() && Instant::now() < wait_deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(started_flag.exists(), "slow build.js did not start in time");

    let err = client2.call("run_disk_saver", json!({})).await.unwrap_err();
    match err {
        IpcError::Rpc(rpc_err) => {
            assert_eq!(rpc_err.code, -32600, "unexpected RPC error: {rpc_err}");
        }
        other => panic!("expected RPC invalid_request error, got: {other}"),
    }

    fs::write(&release_flag, b"go").unwrap();
    let (mut client1, install_res) = install_task.await.unwrap().unwrap();
    assert_eq!(install_res["app"]["state"], "installed");

    let ok_report = client2.call("run_disk_saver", json!({})).await.unwrap();
    assert!(ok_report.get("reclaimed_bytes").is_some());

    client1.call("shutdown", json!({})).await.unwrap();
    drop(client1);
    drop(client2);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(5)).await);
    daemon.wait_and_cleanup();
}
