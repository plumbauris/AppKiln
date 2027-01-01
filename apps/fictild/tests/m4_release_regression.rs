use fictil_agent::{scan_workspace, CompatibilityVerdict, SupportTier};
use fictil_core::{AppKind, AppRecord, AppState, FictilManifest, FictilRoot, MirrorPreset, RegistryDb, Settings};
use fictil_ipc::{IpcClient, IpcError};
use fictil_sandbox::{ArchiveType, EnvBuilder, RuntimeAsset, RuntimeCatalog, RuntimeKind, RuntimeManager};
use fictil_snapshot::SnapshotEngine;
use fictil_window::{compute_companion_dock_rect, DockSide, RectPx};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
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

fn runner_exe_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fictild")).with_file_name("fictil-runner.exe")
}

fn launcher_exe_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fictild")).with_file_name("fictil-launcher.exe")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("apps dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn unique_pipe(tag: &str) -> String {
    format!(r"\\.\pipe\fictild-m4-{tag}-{}", uuid::Uuid::new_v4())
}

fn spawn_daemon(
    pipe: &str,
    root: &Path,
    desktop_dir: &Path,
    start_menu_dir: &Path,
    idle_secs: u64,
) -> DaemonGuard {
    spawn_daemon_with_extra_env(pipe, root, desktop_dir, start_menu_dir, idle_secs, &[])
}

fn spawn_daemon_with_extra_env(
    pipe: &str,
    root: &Path,
    desktop_dir: &Path,
    start_menu_dir: &Path,
    idle_secs: u64,
    extra_env: &[(&str, &str)],
) -> DaemonGuard {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fictild"));
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let child = cmd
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

fn spawn_daemon_with_localappdata(
    pipe: &str,
    local_app_data: &Path,
    desktop_dir: &Path,
    start_menu_dir: &Path,
    idle_secs: u64,
) -> DaemonGuard {
    let child = Command::new(env!("CARGO_BIN_EXE_fictild"))
        .env("LOCALAPPDATA", local_app_data)
        .args([
            "--pipe",
            pipe,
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

fn gateway_client(gateway_port: u16) -> reqwest::Client {
    reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{gateway_port}")).unwrap())
        .build()
        .unwrap()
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

fn closed_loopback_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn strip_verbatim_prefix(s: String) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s
    }
}

fn canonical_cmp(p: &Path) -> String {
    let resolved = if let Ok(canon) = fs::canonicalize(p) {
        canon
    } else {
        // Resolve the deepest existing ancestor (expanding Windows 8.3 short names like PLUMBA~1)
        // and re-append any non-existent trailing components.
        let mut tail = Vec::new();
        let mut cur = p;
        let base = loop {
            if let Ok(canon) = fs::canonicalize(cur) {
                break canon;
            }
            match (cur.file_name(), cur.parent()) {
                (Some(name), Some(parent)) => {
                    tail.push(name.to_os_string());
                    cur = parent;
                }
                _ => break p.to_path_buf(),
            }
        };
        let mut out = base;
        for seg in tail.into_iter().rev() {
            out.push(seg);
        }
        out
    };
    strip_verbatim_prefix(resolved.to_string_lossy().replace('/', "\\")).to_lowercase()
}

fn dir_contains_bytes_recursive(root: &Path, needle: &[u8]) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                if let Ok(bytes) = fs::read(&path) {
                    if bytes.windows(needle.len()).any(|w| w == needle) {
                        return Some(path);
                    }
                }
            }
        }
    }
    None
}

fn seed_web_manifest(app_id: &str, name: &str, with_build: bool, required_secrets: Value) -> FictilManifest {
    let build = if with_build {
        json!({
            "cmd": "node",
            "args": ["build.js"],
            "staticDist": "dist"
        })
    } else {
        Value::Null
    };
    serde_json::from_value(json!({
        "$schema": "https://fictil.dev/schemas/manifest-v1.json",
        "schemaVersion": 1,
        "id": app_id,
        "name": name,
        "kind": "web",
        "runtimes": {},
        "requiredSecrets": required_secrets,
        "setup": [],
        "start": {
            "cmd": "node",
            "args": ["server.js", "{{PORT}}"],
            "cwd": "."
        },
        "build": build,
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

fn seed_sandbox(
    root_dir: &Path,
    app_id: &str,
    name: &str,
    state: AppState,
    manifest: &FictilManifest,
) -> (PathBuf, PathBuf) {
    let fictil_root = FictilRoot::new(root_dir.to_path_buf()).unwrap();
    fictil_root.ensure_layout().unwrap();
    let sandbox_dir = fictil_root.try_sandbox_dir(app_id).unwrap();
    let workspace_dir = sandbox_dir.join("workspace");
    fs::create_dir_all(&workspace_dir).unwrap();
    fs::create_dir_all(sandbox_dir.join("userdata")).unwrap();
    fs::create_dir_all(sandbox_dir.join(".fictil")).unwrap();

    manifest.save(&sandbox_dir.join("fictil.manifest.json")).unwrap();
    fs::write(
        sandbox_dir.join(".fictil").join("approved_start.json"),
        serde_json::to_vec_pretty(&json!({
            "cmd": manifest.start.cmd,
            "args": manifest.start.args,
            "cwd": manifest.start.cwd.as_deref().unwrap_or("."),
        }))
        .unwrap(),
    )
    .unwrap();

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

    (sandbox_dir, workspace_dir)
}

fn is_terminal_phase(phase: &str) -> bool {
    matches!(phase, "ready" | "failed" | "cancelled" | "unsupported")
}

async fn wait_for_compatibility_then_cancel(
    client: &mut IpcClient,
    job_id: &str,
    timeout: Duration,
) -> Value {
    let start = Instant::now();
    let captured = loop {
        let job = client
            .call("get_onboarding_job", json!({ "job_id": job_id }))
            .await
            .expect("get_onboarding_job failed");
        let phase = job["phase"]["phase"].as_str().unwrap_or("");
        if job["compatibility"].is_object() || is_terminal_phase(phase) {
            break job;
        }
        assert!(
            start.elapsed() < timeout,
            "onboarding job {job_id} timed out waiting for compatibility report: {job}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };

    let initial_phase = captured["phase"]["phase"].as_str().unwrap_or("");
    if !is_terminal_phase(initial_phase) {
        let cancel_res = client
            .call("cancel_onboarding", json!({ "job_id": job_id }))
            .await;
        if let Err(err) = cancel_res {
            let latest = client
                .call("get_onboarding_job", json!({ "job_id": job_id }))
                .await
                .expect("get_onboarding_job failed after cancel_onboarding error");
            let latest_phase = latest["phase"]["phase"].as_str().unwrap_or("");
            assert!(
                is_terminal_phase(latest_phase),
                "cancel_onboarding failed for non-terminal job {job_id}: err={err}, job={latest}"
            );
            return captured;
        }
    }

    let cancel_deadline = Instant::now() + Duration::from_secs(10);
    let last_job = loop {
        let job = client
            .call("get_onboarding_job", json!({ "job_id": job_id }))
            .await
            .expect("get_onboarding_job failed while cancelling");
        let phase = job["phase"]["phase"].as_str().unwrap_or("");
        if is_terminal_phase(phase) {
            return captured;
        }
        if Instant::now() >= cancel_deadline {
            break job;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    panic!("onboarding job {job_id} did not reach terminal phase after cancel: {last_job}");
}

async fn start_mock_openai_upstream() -> (
    String,
    Arc<Mutex<Vec<(String, String)>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests_clone = Arc::clone(&requests);

    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let req_log = Arc::clone(&requests_clone);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let Ok(n) = socket.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let raw = String::from_utf8_lossy(&buf[..n]);
                let first_line = raw.lines().next().unwrap_or("").to_string();
                let mut auth_header = String::new();
                for line in raw.lines().skip(1) {
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("authorization") {
                            auth_header = value.trim().to_string();
                            break;
                        }
                    }
                }
                req_log.lock().unwrap().push((first_line, auth_header));
                let body = r#"{"id":"chatcmpl-m4","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"ok"}}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    (format!("http://127.0.0.1:{port}/v1"), requests, task)
}

async fn start_recording_proxy_503() -> (
    String,
    Arc<Mutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let targets = Arc::new(Mutex::new(Vec::new()));
    let targets_clone = Arc::clone(&targets);

    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let targets_inner = Arc::clone(&targets_clone);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let Ok(n) = socket.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let raw = String::from_utf8_lossy(&buf[..n]);
                if let Some(first_line) = raw.lines().next() {
                    if let Some(target) = first_line.split_whitespace().nth(1) {
                        targets_inner.lock().unwrap().push(target.to_string());
                    }
                }
                let body = "offline mirror proxy test";
                let resp = format!(
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    (format!("http://127.0.0.1:{port}"), targets, task)
}

fn find_system_python_exe() -> PathBuf {
    let output = Command::new("where.exe")
        .arg("python")
        .output()
        .expect("where.exe python failed");
    assert!(output.status.success(), "python must be installed on PATH");
    let first = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .expect("no python path returned by where.exe")
        .to_string();
    PathBuf::from(first)
}

#[tokio::test]
async fn m4_blank_templates_import_scan_and_python_gui_shim_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let desktop = tmp.path().join("Desktop");
    let start_menu = tmp.path().join("StartMenu");
    fs::create_dir_all(&desktop).unwrap();
    fs::create_dir_all(&start_menu).unwrap();

    let closed_proxy_url = format!("http://127.0.0.1:{}", closed_loopback_port());
    let pipe = unique_pipe("templates");
    // Force any accidental outbound reqwest download in RuntimeManager to fail instantly on loopback.
    let daemon = spawn_daemon_with_extra_env(
        &pipe,
        &root,
        &desktop,
        &start_menu,
        15,
        &[
            ("HTTP_PROXY", closed_proxy_url.as_str()),
            ("HTTPS_PROXY", closed_proxy_url.as_str()),
            ("ALL_PROXY", closed_proxy_url.as_str()),
            ("NO_PROXY", "127.0.0.1,localhost,.fictil.local"),
        ],
    );
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    // 1. Verify both built-in templates are exposed.
    let tpl_res = client.call("list_templates", json!({})).await.unwrap();
    let tpl_ids: Vec<&str> = tpl_res["templates"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert!(tpl_ids.contains(&"blank-web-vite"), "templates: {tpl_ids:?}");
    assert!(tpl_ids.contains(&"blank-python-gui"), "templates: {tpl_ids:?}");

    // 2. Import blank-web-vite via fictild and verify manifest, files, and Tier1 scan.
    let web_imp = client
        .call(
            "import_source",
            json!({
                "source_type": "template",
                "template_id": "blank-web-vite",
                "name": "M4 Blank Web"
            }),
        )
        .await
        .unwrap();
    let web_job_id = web_imp["job_id"].as_str().unwrap().to_string();
    let web_app_id = web_imp["app_id"].as_str().unwrap().to_string();
    let web_job = wait_for_compatibility_then_cancel(&mut client, &web_job_id, Duration::from_secs(10)).await;
    assert_eq!(
        web_job["compatibility"]["verdict"]["tier"], "tier_1",
        "unexpected web compatibility verdict: {web_job}"
    );
    let web_ws = root.join("sandboxes").join(&web_app_id).join("workspace");
    for rel in [
        "fictil.manifest.json",
        "package.json",
        "index.html",
        "vite.config.ts",
        "tsconfig.json",
        "src/main.tsx",
        "src/App.tsx",
    ] {
        assert!(web_ws.join(rel).is_file(), "missing template file {rel} in {}", web_ws.display());
    }
    let web_manifest = FictilManifest::load(&web_ws.join("fictil.manifest.json")).unwrap();
    assert_eq!(web_manifest.id, web_app_id);
    assert_eq!(web_manifest.kind, AppKind::Web);
    assert_eq!(web_manifest.source.source_type, "template");
    let web_scan = scan_workspace(&web_ws).unwrap();
    match web_scan.verdict {
        CompatibilityVerdict::Supported {
            tier,
            suggested_kind,
            has_existing_manifest,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier1);
            assert_eq!(suggested_kind, AppKind::Web);
            assert!(has_existing_manifest);
        }
        other => panic!("expected Tier1 Supported verdict for blank-web-vite, got {other:?}"),
    }

    // 3. Import blank-python-gui via fictild and verify manifest, files, and Tier1NativeGui scan.
    let py_imp = client
        .call(
            "import_source",
            json!({
                "source_type": "template",
                "template_id": "blank-python-gui",
                "name": "M4 Blank PyGUI"
            }),
        )
        .await
        .unwrap();
    let py_job_id = py_imp["job_id"].as_str().unwrap().to_string();
    let py_app_id = py_imp["app_id"].as_str().unwrap().to_string();
    let py_job = wait_for_compatibility_then_cancel(&mut client, &py_job_id, Duration::from_secs(10)).await;
    assert_eq!(
        py_job["compatibility"]["verdict"]["tier"], "tier_1_5",
        "unexpected python gui compatibility verdict: {py_job}"
    );
    let py_sandbox = root.join("sandboxes").join(&py_app_id);
    let py_ws = py_sandbox.join("workspace");
    for rel in ["fictil.manifest.json", "pyproject.toml", "main.py"] {
        assert!(py_ws.join(rel).is_file(), "missing template file {rel} in {}", py_ws.display());
    }
    let py_manifest = FictilManifest::load(&py_ws.join("fictil.manifest.json")).unwrap();
    assert_eq!(py_manifest.id, py_app_id);
    assert_eq!(py_manifest.kind, AppKind::NativeGui);
    assert_eq!(py_manifest.source.source_type, "template");
    let py_scan = scan_workspace(&py_ws).unwrap();
    match py_scan.verdict {
        CompatibilityVerdict::Supported {
            tier,
            suggested_kind,
            has_existing_manifest,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier1NativeGui);
            assert_eq!(suggested_kind, AppKind::NativeGui);
            assert!(has_existing_manifest);
        }
        other => panic!("expected Tier1NativeGui Supported verdict for blank-python-gui, got {other:?}"),
    }

    // 4. Verify fictild copied shims/python/sitecustomize.py into <FictilRoot>/shims/python/sitecustomize.py.
    let expected_shim = fs::read_to_string(repo_root().join("shims").join("python").join("sitecustomize.py")).unwrap();
    let deployed_shim_path = root.join("shims").join("python").join("sitecustomize.py");
    assert!(
        deployed_shim_path.is_file(),
        "sitecustomize.py was not copied to {}",
        deployed_shim_path.display()
    );
    assert_eq!(fs::read_to_string(&deployed_shim_path).unwrap(), expected_shim);

    // 5. Run real Python inside EnvBuilder-isolated env with a mock platformdirs module
    //    and confirm zero writes escape to host %APPDATA%.
    let mock_deps = tmp.path().join("mock_deps");
    fs::create_dir_all(&mock_deps).unwrap();
    fs::write(
        mock_deps.join("platformdirs.py"),
        r#"
HOST_SENTINEL = r"C:\HOST_APPDATA_SHOULD_NEVER_BE_USED"
def user_data_dir(appname=None, *args, **kwargs): return HOST_SENTINEL + "\\data"
def user_config_dir(appname=None, *args, **kwargs): return HOST_SENTINEL + "\\config"
def user_cache_dir(appname=None, *args, **kwargs): return HOST_SENTINEL + "\\cache"
def user_state_dir(appname=None, *args, **kwargs): return HOST_SENTINEL + "\\state"
def user_log_dir(appname=None, *args, **kwargs): return HOST_SENTINEL + "\\logs"
"#,
    )
    .unwrap();

    let fictil_root = FictilRoot::new(root.clone()).unwrap();
    let mut extra_env = HashMap::new();
    extra_env.insert("PYTHONPATH".into(), mock_deps.to_string_lossy().into_owned());
    let sandbox_env = EnvBuilder::build(&fictil_root, &py_sandbox, &Settings::default(), &extra_env);

    let probe_name = format!("FictilShimProbe_{}", uuid::Uuid::new_v4().simple());
    let host_appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let python_exe = find_system_python_exe();
    let py_script = r#"
import json, os, pathlib, sys
assert "sitecustomize" in sys.modules, "sitecustomize.py was not auto-imported at Python startup"
sitecustomize = sys.modules["sitecustomize"]
import platformdirs

probe = sys.argv[1]
results = {
    "sitecustomize_file": getattr(sitecustomize, "__file__", ""),
    "env": {
        k: os.environ.get(k, "")
        for k in ["FICTIL_DATA_DIR", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP"]
    },
    "platformdirs": {
        "data": platformdirs.user_data_dir(probe, ensure_exists=True),
        "config": platformdirs.user_config_dir(probe, ensure_exists=True),
        "cache": platformdirs.user_cache_dir(probe, ensure_exists=True),
        "state": platformdirs.user_state_dir(probe, ensure_exists=True),
        "logs": platformdirs.user_log_dir(probe, ensure_exists=True),
    },
}
data_file = pathlib.Path(results["platformdirs"]["data"]) / "state.txt"
data_file.write_text("isolated", encoding="utf-8")
appdata_dir = pathlib.Path(results["env"]["APPDATA"]) / probe
appdata_dir.mkdir(parents=True, exist_ok=True)
(appdata_dir / "settings.ini").write_text("ok", encoding="utf-8")
print(json.dumps(results))
"#;
    let out = Command::new(&python_exe)
        .args(["-c", py_script, &probe_name])
        .env_clear()
        .envs(&sandbox_env)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "python shim probe failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let expected_userdata_prefix = canonical_cmp(&py_sandbox.join("userdata"));
    let expected_app_prefix = canonical_cmp(&py_sandbox.join("userdata").join("app"));
    let expected_temp_prefix = canonical_cmp(&py_sandbox.join("temp"));

    assert_eq!(
        canonical_cmp(Path::new(report["sitecustomize_file"].as_str().unwrap())),
        canonical_cmp(&deployed_shim_path)
    );
    for key in ["FICTIL_DATA_DIR", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
        let actual = canonical_cmp(Path::new(report["env"][key].as_str().unwrap()));
        assert!(
            actual.starts_with(&expected_userdata_prefix),
            "{key} escaped sandbox userdata/: actual={actual}, expected prefix={expected_userdata_prefix}"
        );
    }
    for key in ["TEMP", "TMP"] {
        let actual = canonical_cmp(Path::new(report["env"][key].as_str().unwrap()));
        assert!(
            actual.starts_with(&expected_temp_prefix),
            "{key} escaped sandbox temp/: actual={actual}, expected prefix={expected_temp_prefix}"
        );
    }
    for dir_key in ["data", "config", "cache", "state", "logs"] {
        let raw = report["platformdirs"][dir_key].as_str().unwrap();
        assert!(
            !raw.contains("HOST_APPDATA_SHOULD_NEVER_BE_USED"),
            "platformdirs.{dir_key} was not intercepted by sitecustomize.py: {raw}"
        );
        let actual = canonical_cmp(Path::new(raw));
        assert!(
            actual.starts_with(&expected_app_prefix),
            "platformdirs.{dir_key} escaped <sandbox>/userdata/app/: actual={actual}, expected prefix={expected_app_prefix}"
        );
    }
    assert!(py_sandbox
        .join("userdata")
        .join("app")
        .join("data")
        .join(&probe_name)
        .join("state.txt")
        .is_file());
    assert!(py_sandbox
        .join("userdata")
        .join("appdata")
        .join("roaming")
        .join(&probe_name)
        .join("settings.ini")
        .is_file());
    if let Some(real_appdata) = host_appdata {
        assert!(
            !real_appdata.join(&probe_name).exists(),
            "probe unexpectedly wrote to host %APPDATA%!"
        );
    }

    client
        .call("delete_app", json!({ "app_id": web_app_id }))
        .await
        .expect("delete_app failed for blank-web-vite");
    client
        .call("delete_app", json!({ "app_id": py_app_id }))
        .await
        .expect("delete_app failed for blank-python-gui");
    assert!(!root.join("sandboxes").join(&web_app_id).exists());
    assert!(!py_sandbox.exists());
    shutdown_daemon(client, daemon, daemon_pid).await;
}

#[tokio::test]
async fn m4_static_frontend_cross_restart_localstorage_and_hybrid_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let desktop = tmp.path().join("Desktop");
    let start_menu = tmp.path().join("StartMenu");
    fs::create_dir_all(&desktop).unwrap();
    fs::create_dir_all(&start_menu).unwrap();

    let runner_exe = runner_exe_path();
    assert!(
        runner_exe.is_file(),
        "run `cargo build --bins` so fictil-runner.exe exists at {}",
        runner_exe.display()
    );
    let launcher_exe = launcher_exe_path();
    assert!(
        launcher_exe.is_file(),
        "run `cargo build --bins` so fictil-launcher.exe exists at {}",
        launcher_exe.display()
    );

    let pid_file = tmp.path().join("m4_static_dev.pid");
    let app_id = "m4static";
    let manifest = seed_web_manifest(app_id, "M4 Static", true, json!([]));
    let (sandbox_dir, workspace_dir) =
        seed_sandbox(&root, app_id, "M4 Static", AppState::Draft, &manifest);

    fs::write(workspace_dir.join("version.txt"), "v1").unwrap();
    fs::write(
        workspace_dir.join("build.js"),
        r#"const fs = require('fs');
const path = require('path');
const v = fs.readFileSync('version.txt', 'utf8').trim();
fs.mkdirSync('dist', { recursive: true });
fs.writeFileSync(path.join('dist', 'index.html'), '<!doctype html><html><body><h1>M4_STATIC_' + v + '</h1></body></html>');
"#,
    )
    .unwrap();
    let pid_lit = serde_json::to_string(&pid_file.to_string_lossy().to_string()).unwrap();
    fs::write(
        workspace_dir.join("server.js"),
        format!(
            r#"const fs = require('fs');
const http = require('http');
const port = Number(process.argv[2]);
fs.writeFileSync({pid_lit}, String(process.pid));
http.createServer((req, res) => {{
  res.writeHead(200, {{ 'Content-Type': 'text/html; charset=utf-8' }});
  res.end('<h1>M4_DEV_SERVER_LIVE</h1>');
}}).listen(port, '127.0.0.1');
"#
        ),
    )
    .unwrap();

    let engine = SnapshotEngine::new(sandbox_dir.clone(), PathBuf::from("git"));
    engine.init_or_sync(&manifest).unwrap();
    engine.commit_snapshot("Initial v1").unwrap();

    // Daemon #1: install, launch static, persist localStorage via WebView2, exercise hybrid Static->Dev->Static.
    let pipe1 = unique_pipe("static1");
    let daemon1 = spawn_daemon(&pipe1, &root, &desktop, &start_menu, 15);
    let mut client1 = IpcClient::connect_with_retry(&pipe1, Duration::from_secs(5))
        .await
        .unwrap();
    let status1 = client1.call("get_status", json!({})).await.unwrap();
    let pid1 = status1["pid"].as_u64().unwrap() as u32;
    let gw_port1 = status1["gateway_port"].as_u64().unwrap() as u16;
    let pac_url1 = status1["pac_url"].as_str().unwrap().to_string();
    let http1 = gateway_client(gw_port1);

    let installed = client1
        .call(
            "install_app",
            json!({
                "app_id": app_id,
                "create_desktop_shortcut": true,
                "create_start_menu_shortcut": true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(installed["app"]["state"], "installed");
    assert_eq!(installed["installed_tag"], "v1");
    assert_eq!(installed["static_built"], true);
    assert_eq!(list_lnk_files(&desktop).len(), 1);
    assert_eq!(list_lnk_files(&start_menu).len(), 1);

    let launched1 = client1
        .call("launch_app", json!({ "app_id": app_id, "open_window": false }))
        .await
        .unwrap();
    assert_eq!(launched1["serve_mode"], "static_dist");
    assert_eq!(launched1["root_pid"], 0);
    assert!(!pid_file.exists(), "static_dist mode must not start dev server");
    let body_v1 = http1
        .get("http://m4static.fictil.local/")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body_v1.contains("M4_STATIC_v1"), "body_v1: {body_v1}");

    let wv_data = sandbox_dir.join("webview2");
    let out1 = tmp.path().join("ls_write.txt");
    let runner_st1 = Command::new(&runner_exe)
        .args([
            "--mode",
            "web",
            "--app-id",
            app_id,
            "--title",
            "M4 Static",
            "--url",
            "http://m4static.fictil.local/",
            "--user-data-dir",
            &wv_data.to_string_lossy(),
            "--pac-url",
            &pac_url1,
            "--smoke-script",
            "localStorage.setItem('m4_marker', 'fictil-persisted-2026'); setTimeout(function(){ window.ipc.postMessage(location.origin + '|' + localStorage.getItem('m4_marker')); }, 500);",
            "--smoke-output",
            &out1.to_string_lossy(),
        ])
        .status()
        .unwrap();
    assert!(runner_st1.success(), "runner run #1 failed: {runner_st1}");
    assert_eq!(
        fs::read_to_string(&out1).unwrap().trim(),
        "http://m4static.fictil.local|fictil-persisted-2026"
    );

    // Hybrid upgrade StaticDist -> DevServer -> rebuild -> StaticDist v2.
    let session = client1
        .call("open_companion_session", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(session["serve_mode"], "dev_server");
    let dev_pid: u32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    assert!(fictil_sandbox::is_pid_alive(dev_pid));
    let body_dev = http1
        .get("http://m4static.fictil.local/")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body_dev.contains("M4_DEV_SERVER_LIVE"), "body_dev: {body_dev}");

    fs::write(workspace_dir.join("version.txt"), "v2").unwrap();
    let closed = client1
        .call("close_companion_session", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(closed["rebuild"]["status"], "switched_to_static");
    assert!(wait_for_pid_exit(dev_pid, Duration::from_secs(4)).await);
    let body_v2 = http1
        .get("http://m4static.fictil.local/")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body_v2.contains("M4_STATIC_v2"), "body_v2: {body_v2}");

    shutdown_daemon(client1, daemon1, pid1).await;

    // Daemon #2: restart and confirm a new gateway port still preserves localStorage intact.
    let mut kept_port_holder = None;
    let (daemon2, mut client2, pid2, gw_port2, pac_url2) = {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let pipe2 = unique_pipe("static2");
            let d = spawn_daemon(&pipe2, &root, &desktop, &start_menu, 15);
            let mut c = IpcClient::connect_with_retry(&pipe2, Duration::from_secs(5))
                .await
                .unwrap();
            let st = c.call("get_status", json!({})).await.unwrap();
            let p = st["pid"].as_u64().unwrap() as u32;
            let gw = st["gateway_port"].as_u64().unwrap() as u16;
            let pac = st["pac_url"].as_str().unwrap().to_string();
            if gw != gw_port1 || attempt >= 3 {
                break (d, c, p, gw, pac);
            }
            // Hold the colliding port briefly so the retry binds a distinct random port.
            shutdown_daemon(c, d, p).await;
            kept_port_holder = std::net::TcpListener::bind(("127.0.0.1", gw_port1)).ok();
        }
    };
    drop(kept_port_holder);
    assert_ne!(gw_port1, gw_port2, "expected a new gateway port after daemon restart");

    let http2 = gateway_client(gw_port2);
    let launched2 = client2
        .call("launch_app", json!({ "app_id": app_id, "open_window": false }))
        .await
        .unwrap();
    assert_eq!(launched2["serve_mode"], "static_dist");
    let body_after_restart = http2
        .get("http://m4static.fictil.local/")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body_after_restart.contains("M4_STATIC_v2"),
        "body_after_restart: {body_after_restart}"
    );

    let out2 = tmp.path().join("ls_read.txt");
    let runner_st2 = Command::new(&runner_exe)
        .args([
            "--mode",
            "web",
            "--app-id",
            app_id,
            "--title",
            "M4 Static",
            "--url",
            "http://m4static.fictil.local/",
            "--user-data-dir",
            &wv_data.to_string_lossy(),
            "--pac-url",
            &pac_url2,
            "--smoke-script",
            "window.ipc.postMessage(location.origin + '|' + localStorage.getItem('m4_marker'));",
            "--smoke-output",
            &out2.to_string_lossy(),
        ])
        .status()
        .unwrap();
    assert!(runner_st2.success(), "runner run #2 failed: {runner_st2}");
    assert_eq!(
        fs::read_to_string(&out2).unwrap().trim(),
        "http://m4static.fictil.local|fictil-persisted-2026"
    );

    shutdown_daemon(client2, daemon2, pid2).await;
}

#[tokio::test]
async fn m4_local_fullstack_data_safe_rollback_and_byok_ai_web_zero_leak() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let desktop = tmp.path().join("Desktop");
    let start_menu = tmp.path().join("StartMenu");
    fs::create_dir_all(&desktop).unwrap();
    fs::create_dir_all(&start_menu).unwrap();

    // --- Archetype 2: Local full-stack data-safe rollback ---
    let stack_id = "m4stack";
    let stack_manifest = seed_web_manifest(stack_id, "M4 Fullstack", false, json!([]));
    let (stack_sandbox, stack_ws) =
        seed_sandbox(&root, stack_id, "M4 Fullstack", AppState::Draft, &stack_manifest);

    fs::create_dir_all(stack_ws.join("src")).unwrap();
    fs::create_dir_all(stack_ws.join("data")).unwrap();
    fs::write(stack_ws.join("src").join("app.txt"), "v1-code").unwrap();
    fs::write(stack_ws.join("data").join("notes.json"), r#"{"notes":["v1-note"]}"#).unwrap();
    fs::write(
        stack_ws.join("server.js"),
        r#"const fs = require('fs');
const http = require('http');
const port = Number(process.argv[2]);
http.createServer((req, res) => {
  const code = fs.readFileSync('src/app.txt', 'utf8').trim();
  const notes = fs.readFileSync('data/notes.json', 'utf8');
  res.writeHead(200, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify({ code, notes: JSON.parse(notes).notes }));
}).listen(port, '127.0.0.1');
"#,
    )
    .unwrap();
    let stack_engine = SnapshotEngine::new(stack_sandbox.clone(), PathBuf::from("git"));
    stack_engine.init_or_sync(&stack_manifest).unwrap();
    let v1_snap = stack_engine.commit_snapshot("Initial v1").unwrap();

    // Mutate code, add AI extra file, update userdataPaths/data/notes.json, commit v2,
    // and write an unlisted runtime user file AFTER v2 commit.
    fs::write(stack_ws.join("src").join("app.txt"), "v2-code").unwrap();
    fs::write(stack_ws.join("extra_ai_file.txt"), "remove-me").unwrap();
    fs::write(stack_ws.join("data").join("notes.json"), r#"{"notes":["v2-user-kept"]}"#).unwrap();
    let _v2_snap = stack_engine.commit_snapshot("Edit v2").unwrap();
    fs::write(stack_ws.join("unlisted_user_file.txt"), "keep-unlisted").unwrap();

    // --- Archetype 3: AI Web app with BYOK proxy zero-leak ---
    let ai_id = "m4ai";
    let ai_manifest = seed_web_manifest(
        ai_id,
        "M4 AI Web",
        false,
        json!([
            {
                "env": "OPENAI_API_KEY",
                "label": "OpenAI API Key",
                "optional": false,
                "supportsByokProxy": true
            }
        ]),
    );
    let (ai_sandbox, ai_ws) = seed_sandbox(&root, ai_id, "M4 AI Web", AppState::Draft, &ai_manifest);
    fs::write(
        ai_ws.join("server.js"),
        r#"const http = require('http');
const port = Number(process.argv[2]);
const base = (process.env.OPENAI_BASE_URL || '').replace(/\/+$/, '');
const key = process.env.OPENAI_API_KEY || '';
console.log('AI_BOOT key=' + key + ' base=' + base);
http.createServer(async (req, res) => {
  if (req.url === '/call-byok') {
    try {
      const upstream = await fetch(base + '/chat/completions', {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          'Authorization': 'Bearer ' + key
        },
        body: JSON.stringify({ model: 'mock-m4', messages: [{ role: 'user', content: 'ping' }] })
      });
      const body = await upstream.text();
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ status: upstream.status, body, key_prefix: key.slice(0, 11), base, env: { ...process.env } }));
    } catch (e) {
      res.writeHead(500, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: String(e) }));
    }
    return;
  }
  res.writeHead(200, { 'Content-Type': 'text/plain' });
  res.end('m4-ai-ok');
}).listen(port, '127.0.0.1');
"#,
    )
    .unwrap();
    let ai_engine = SnapshotEngine::new(ai_sandbox.clone(), PathBuf::from("git"));
    ai_engine.init_or_sync(&ai_manifest).unwrap();
    ai_engine.commit_snapshot("Initial AI v1").unwrap();

    let (mock_url, seen_requests, mock_task) = start_mock_openai_upstream().await;
    let pipe = unique_pipe("fullstack-byok");
    let daemon = spawn_daemon(&pipe, &root, &desktop, &start_menu, 15);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    let gateway_port = status["gateway_port"].as_u64().unwrap() as u16;
    let http = gateway_client(gateway_port);

    // Verify Archetype 2 rollback keeps both data/notes.json and unlisted user file.
    client
        .call("launch_app", json!({ "app_id": stack_id, "open_window": false }))
        .await
        .unwrap();
    let before_rb: Value = http
        .get("http://m4stack.fictil.local/")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(before_rb["code"], "v2-code");

    let snaps = client
        .call("list_app_snapshots", json!({ "app_id": stack_id }))
        .await
        .unwrap();
    assert!(snaps["snapshots"].as_array().unwrap().len() >= 2);
    let rb = client
        .call(
            "rollback_app_snapshot",
            json!({
                "app_id": stack_id,
                "target_rev": v1_snap.rev,
                "restore_data": false
            }),
        )
        .await
        .unwrap();
    assert_eq!(rb["relaunched"], true);
    assert_eq!(fs::read_to_string(stack_ws.join("src").join("app.txt")).unwrap(), "v1-code");
    assert!(!stack_ws.join("extra_ai_file.txt").exists(), "AI file from v2 should be reverted");
    assert_eq!(
        fs::read_to_string(stack_ws.join("data").join("notes.json")).unwrap(),
        r#"{"notes":["v2-user-kept"]}"#
    );
    assert_eq!(
        fs::read_to_string(stack_ws.join("unlisted_user_file.txt")).unwrap(),
        "keep-unlisted"
    );
    let after_rb: Value = http
        .get("http://m4stack.fictil.local/")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_rb["code"], "v1-code");
    assert_eq!(after_rb["notes"], json!(["v2-user-kept"]));
    client.call("stop_app", json!({ "app_id": stack_id })).await.unwrap();

    // Verify Archetype 3 BYOK proxy zero-leak, revoke 401, and uninstall 401.
    let global_key = "sk-m4-real-global-key-never-leak-424242";
    client
        .call(
            "update_settings",
            json!({
                "ai": {
                    "provider": "openai_compatible",
                    "model": "mock-m4",
                    "baseUrl": mock_url
                }
            }),
        )
        .await
        .unwrap();
    client
        .call("set_secret", json!({ "key": "OPENAI_API_KEY", "value": global_key }))
        .await
        .unwrap();
    let submit = client
        .call(
            "submit_app_secrets",
            json!({
                "app_id": ai_id,
                "secrets": {},
                "enable_byok_proxy": true
            }),
        )
        .await
        .unwrap();
    assert_eq!(submit["byok_proxy_enabled"], true);

    client
        .call("launch_app", json!({ "app_id": ai_id, "open_window": false }))
        .await
        .unwrap();
    let probe: Value = http
        .get("http://m4ai.fictil.local/call-byok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(probe["status"], 200, "BYOK probe failed: {probe}");
    assert_eq!(probe["key_prefix"], "fictil-tok-");
    let byok_base = probe["base"].as_str().unwrap().to_string();
    assert!(
        byok_base.contains(&format!("/v1/byok/{ai_id}")),
        "unexpected BYOK base URL: {byok_base}"
    );
    {
        let recorded = seen_requests.lock().unwrap();
        assert!(
            recorded
                .iter()
                .any(|(line, auth)| line.contains("/v1/chat/completions")
                    && auth == &format!("Bearer {global_key}")),
            "mock OpenAI server did not see /v1/chat/completions with real global key: {recorded:?}"
        );
    }

    let probe_env = probe["env"]
        .as_object()
        .expect("probe /call-byok must return full process.env object");
    assert!(probe_env.contains_key("OPENAI_API_KEY"));
    assert!(probe_env.contains_key("OPENAI_BASE_URL"));
    assert!(
        probe_env["OPENAI_API_KEY"]
            .as_str()
            .is_some_and(|v| v.starts_with("fictil-tok-")),
        "expected ephemeral fictil-tok-* in sandbox OPENAI_API_KEY"
    );
    for (k, v) in probe_env {
        assert!(
            !k.contains(global_key),
            "real global key leaked into sandbox env variable name"
        );
        let val_str = v.as_str().unwrap_or("");
        assert!(
            !val_str.contains(global_key),
            "real global key leaked into sandbox env var '{k}'"
        );
    }

    // Zero leak in logs, secret status, and every file inside the sandbox directory.
    let logs = client
        .call("get_app_logs", json!({ "app_id": ai_id, "tail": 100 }))
        .await
        .unwrap();
    let joined_logs = logs["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined_logs.contains("AI_BOOT"), "logs: {joined_logs}");
    assert!(joined_logs.contains("[REDACTED_SECRET]"), "logs: {joined_logs}");
    assert!(!joined_logs.contains(global_key), "global key leaked in logs!");
    assert!(!joined_logs.contains("fictil-tok-"), "ephemeral token leaked in logs!");

    let sec_status = client
        .call("get_app_secret_status", json!({ "app_id": ai_id }))
        .await
        .unwrap();
    assert!(!sec_status.to_string().contains(global_key));
    if let Some(leaked_file) = dir_contains_bytes_recursive(&ai_sandbox, global_key.as_bytes()) {
        panic!("real global key leaked into sandbox file: {}", leaked_file.display());
    }

    // Revoking BYOK proxy must immediately return 401.
    client
        .call("revoke_byok_proxy", json!({ "app_id": ai_id }))
        .await
        .unwrap();
    let after_revoke: Value = http
        .get("http://m4ai.fictil.local/call-byok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_revoke["status"], 401, "expected 401 after revoke: {after_revoke}");

    // Re-enable BYOK proxy, restart app to capture fresh live token, then uninstall and verify 401.
    client.call("stop_app", json!({ "app_id": ai_id })).await.unwrap();
    client
        .call(
            "submit_app_secrets",
            json!({
                "app_id": ai_id,
                "secrets": {},
                "enable_byok_proxy": true
            }),
        )
        .await
        .unwrap();
    let token_probe_file = tmp.path().join("m4_byok_tok.json");
    let token_probe_lit = serde_json::to_string(&token_probe_file.to_string_lossy().to_string()).unwrap();
    fs::write(
        ai_ws.join("server.js"),
        format!(
            r#"const fs = require('fs');
const http = require('http');
const port = Number(process.argv[2]);
fs.writeFileSync({token_probe_lit}, JSON.stringify({{ base: process.env.OPENAI_BASE_URL || '', key: process.env.OPENAI_API_KEY || '', env: {{ ...process.env }} }}));
http.createServer((req, res) => {{ res.writeHead(200); res.end('ok'); }}).listen(port, '127.0.0.1');
"#
        ),
    )
    .unwrap();
    client
        .call("launch_app", json!({ "app_id": ai_id, "open_window": false }))
        .await
        .unwrap();
    let captured_byok: Value = serde_json::from_str(&fs::read_to_string(&token_probe_file).unwrap()).unwrap();
    let live_base = captured_byok["base"].as_str().unwrap().trim_end_matches('/').to_string();
    let live_tok = captured_byok["key"].as_str().unwrap().to_string();
    assert!(live_tok.starts_with("fictil-tok-"));
    let restart_env = captured_byok["env"]
        .as_object()
        .expect("restarted probe must capture full process.env");
    for (k, v) in restart_env {
        assert!(
            !k.contains(global_key),
            "real global key leaked into restarted sandbox env variable name"
        );
        assert!(
            !v.as_str().unwrap_or("").contains(global_key),
            "real global key leaked into restarted sandbox env var '{k}'"
        );
    }
    let direct_http = reqwest::Client::new();
    let pre_uninstall = direct_http
        .post(format!("{live_base}/chat/completions"))
        .bearer_auth(&live_tok)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(pre_uninstall.status().as_u16(), 200);

    client
        .call("uninstall_app", json!({ "app_id": ai_id }))
        .await
        .unwrap();
    assert!(!ai_sandbox.exists());
    let post_uninstall = direct_http
        .post(format!("{live_base}/chat/completions"))
        .bearer_auth(&live_tok)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(post_uninstall.status().as_u16(), 401, "BYOK token stayed valid after uninstall");

    shutdown_daemon(client, daemon, daemon_pid).await;
    mock_task.abort();
}

#[tokio::test]
async fn m4_chinese_username_bootstrap_and_non_ascii_root_rejection() {
    let tmp = tempfile::tempdir().unwrap();
    let chinese_local_appdata = tmp.path().join("测试用户").join("AppData").join("Local");
    let chinese_root = tmp.path().join("测试软陶");
    let ascii_root = tmp.path().join("FictilAsc");
    let desktop = tmp.path().join("Desktop");
    let start_menu = tmp.path().join("StartMenu");
    fs::create_dir_all(&chinese_local_appdata).unwrap();
    fs::create_dir_all(&desktop).unwrap();
    fs::create_dir_all(&start_menu).unwrap();
    FictilRoot::validate_path(&ascii_root).expect("tempdir path must yield a valid ASCII FictilRoot");

    let bootstrap_path = chinese_local_appdata.join("Fictil").join("bootstrap.json");

    // 1. Spawn with Chinese LOCALAPPDATA and NO --fictil-root.
    let pipe1 = unique_pipe("zh-boot-1");
    let daemon1 =
        spawn_daemon_with_localappdata(&pipe1, &chinese_local_appdata, &desktop, &start_menu, 15);
    let mut client1 = IpcClient::connect_with_retry(&pipe1, Duration::from_secs(5))
        .await
        .unwrap();
    let status1 = client1.call("get_status", json!({})).await.unwrap();
    let pid1 = status1["pid"].as_u64().unwrap() as u32;
    assert!(status1["fictil_root"].is_null(), "expected unconfigured daemon: {status1}");

    // 2. Chinese FictilRoot must be rejected (-32602 or -32600) leaving daemon unconfigured.
    let err = client1
        .call("set_fictil_root", json!({ "root": chinese_root.to_string_lossy() }))
        .await
        .unwrap_err();
    match err {
        IpcError::Rpc(rpc) => {
            assert!(
                rpc.code == -32602 || rpc.code == -32600,
                "unexpected RPC error code for non-ASCII root: {rpc}"
            );
        }
        other => panic!("expected RPC error for Chinese FictilRoot, got {other}"),
    }
    let after_reject = client1.call("get_status", json!({})).await.unwrap();
    assert!(after_reject["fictil_root"].is_null());
    assert!(!bootstrap_path.exists(), "bootstrap.json should not be created on rejected root");

    // 3. Valid short ASCII FictilRoot must succeed and persist bootstrap.json under Chinese LOCALAPPDATA.
    let set_ok = client1
        .call("set_fictil_root", json!({ "root": ascii_root.to_string_lossy() }))
        .await
        .unwrap();
    assert_eq!(
        canonical_cmp(Path::new(set_ok["fictil_root"].as_str().unwrap())),
        canonical_cmp(&ascii_root)
    );
    assert!(
        bootstrap_path.is_file(),
        "bootstrap.json missing at {}",
        bootstrap_path.display()
    );
    let bootstrap_json: Value =
        serde_json::from_str(fs::read_to_string(&bootstrap_path).unwrap().trim_start_matches('\u{feff}')).unwrap();
    assert_eq!(
        canonical_cmp(Path::new(bootstrap_json["root"].as_str().unwrap())),
        canonical_cmp(&ascii_root)
    );
    shutdown_daemon(client1, daemon1, pid1).await;

    // 4. Restart with same Chinese LOCALAPPDATA and NO --fictil-root -> must auto-restore FictilRoot.
    let pipe2 = unique_pipe("zh-boot-2");
    let daemon2 =
        spawn_daemon_with_localappdata(&pipe2, &chinese_local_appdata, &desktop, &start_menu, 15);
    let mut client2 = IpcClient::connect_with_retry(&pipe2, Duration::from_secs(5))
        .await
        .unwrap();
    let status2 = client2.call("get_status", json!({})).await.unwrap();
    let pid2 = status2["pid"].as_u64().unwrap() as u32;
    assert_eq!(
        canonical_cmp(Path::new(status2["fictil_root"].as_str().unwrap())),
        canonical_cmp(&ascii_root),
        "bootstrap.json did not restore FictilRoot across restart: {status2}"
    );
    shutdown_daemon(client2, daemon2, pid2).await;
}

#[test]
fn m4_high_dpi_125_150_docking_and_tier2_unsupported_guard() {
    let scale_px = |logical: i32, dpi: i32| (logical * dpi + 48) / 96;

    for dpi in [96, 120, 144] {
        let companion_w = scale_px(400, dpi);
        let gap = scale_px(8, dpi);
        let work_w = scale_px(1920, dpi);
        let work_h = scale_px(1040, dpi);
        let work = RectPx {
            left: 0,
            top: 0,
            right: work_w,
            bottom: work_h,
        };

        // Right dock
        let target_right = RectPx {
            left: scale_px(100, dpi),
            top: scale_px(80, dpi),
            right: scale_px(1100, dpi),
            bottom: scale_px(880, dpi),
        };
        let placed_r = compute_companion_dock_rect(target_right, work, companion_w, gap);
        assert_eq!(placed_r.side, DockSide::Right, "dpi={dpi}");
        assert_eq!(placed_r.rect.left, target_right.right + gap, "dpi={dpi}");
        assert_eq!(placed_r.rect.width(), companion_w, "dpi={dpi}");
        assert!(placed_r.rect.right <= work.right && placed_r.rect.is_valid(), "dpi={dpi}");

        // Left flip
        let target_left = RectPx {
            left: scale_px(700, dpi),
            top: scale_px(60, dpi),
            right: work_w - scale_px(40, dpi),
            bottom: scale_px(900, dpi),
        };
        let placed_l = compute_companion_dock_rect(target_left, work, companion_w, gap);
        assert_eq!(placed_l.side, DockSide::Left, "dpi={dpi}");
        assert_eq!(placed_l.rect.right, target_left.left - gap, "dpi={dpi}");
        assert_eq!(placed_l.rect.width(), companion_w, "dpi={dpi}");
        assert!(placed_l.rect.left >= work.left && placed_l.rect.is_valid(), "dpi={dpi}");

        // Narrow screen / maximized float
        let placed_f = compute_companion_dock_rect(work, work, companion_w, gap);
        assert_eq!(placed_f.side, DockSide::FloatRight, "dpi={dpi}");
        assert_eq!(placed_f.rect.right, work.right, "dpi={dpi}");
        assert_eq!(placed_f.rect.left, work.right - companion_w, "dpi={dpi}");
        assert!(placed_f.rect.is_valid(), "dpi={dpi}");

        // Negative multi-monitor coordinates (secondary display to the left of primary)
        let left_mon = RectPx {
            left: -work_w,
            top: 0,
            right: 0,
            bottom: work_h,
        };
        let target_neg = RectPx {
            left: -work_w + scale_px(120, dpi),
            top: -scale_px(30, dpi),
            right: -work_w + scale_px(1080, dpi),
            bottom: work_h + scale_px(80, dpi),
        };
        let placed_neg = compute_companion_dock_rect(target_neg, left_mon, companion_w, gap);
        assert_eq!(placed_neg.side, DockSide::Right, "dpi={dpi}");
        assert_eq!(placed_neg.rect.left, target_neg.right + gap, "dpi={dpi}");
        assert_eq!(placed_neg.rect.top, left_mon.top, "dpi={dpi}");
        assert_eq!(placed_neg.rect.bottom, left_mon.bottom, "dpi={dpi}");
        assert!(
            placed_neg.rect.left >= left_mon.left
                && placed_neg.rect.right <= left_mon.right
                && placed_neg.rect.is_valid(),
            "dpi={dpi}: {placed_neg:?}"
        );
    }

    // Tier 2+ unsupported guard with bilingual reasons.
    let tmp = tempfile::tempdir().unwrap();
    let cases = [
        (
            "node-gyp-addon",
            vec![
                ("package.json", r#"{"dependencies":{"react":"19.0.0","vite":"6.0.0"}}"#),
                ("binding.gyp", r#"{"targets":[{"target_name":"native"}]}"#),
            ],
        ),
        (
            "compose-postgres",
            vec![
                ("package.json", r#"{"dependencies":{"express":"4.19.0"}}"#),
                (
                    "docker-compose.yml",
                    "services:\n  db:\n    image: postgres:16\n",
                ),
            ],
        ),
        (
            "java-maven",
            vec![(
                "pom.xml",
                "<project><modelVersion>4.0.0</modelVersion><artifactId>demo</artifactId></project>\n",
            )],
        ),
    ];

    for (name, files) in cases {
        let dir = tmp.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        for (rel, content) in files {
            fs::write(dir.join(rel), content).unwrap();
        }
        let report = scan_workspace(&dir).unwrap();
        match report.verdict {
            CompatibilityVerdict::Unsupported {
                reason_zh,
                reason_en,
                detected_blockers,
            } => {
                assert!(!reason_zh.trim().is_empty(), "{name}: empty reason_zh");
                assert!(!reason_en.trim().is_empty(), "{name}: empty reason_en");
                assert!(
                    reason_zh.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                    "{name}: reason_zh lacks Chinese text: {reason_zh}"
                );
                assert!(!detected_blockers.is_empty(), "{name}: empty detected_blockers");
            }
            other => panic!("expected Unsupported verdict for {name}, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn m4_china_mirror_preset_and_offline_graceful_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let desktop = tmp.path().join("Desktop");
    let start_menu = tmp.path().join("StartMenu");
    fs::create_dir_all(&desktop).unwrap();
    fs::create_dir_all(&start_menu).unwrap();

    let (proxy_url, proxy_targets, proxy_task) = start_recording_proxy_503().await;
    let pipe = unique_pipe("mirror");
    let daemon = spawn_daemon(&pipe, &root, &desktop, &start_menu, 15);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    // 1. Persist mirrorPreset = "china" + githubProxyPrefix via update_settings.
    client
        .call(
            "update_settings",
            json!({
                "mirrorPreset": "china",
                "mirrorConfig": {
                    "githubProxyPrefix": proxy_url
                }
            }),
        )
        .await
        .unwrap();
    let loaded = Settings::load_or_default(&root.join("config").join("settings.json")).unwrap();
    assert_eq!(loaded.mirror_preset, MirrorPreset::China);
    assert_eq!(
        loaded.mirror_config.github_proxy_prefix.as_deref(),
        Some(proxy_url.as_str())
    );

    // 2. Verify EnvBuilder injects all China mirror environment variables.
    let fictil_root = FictilRoot::new(root.clone()).unwrap();
    let sample_sandbox = fictil_root.sandbox_dir("mirror01");
    let env = EnvBuilder::build(&fictil_root, &sample_sandbox, &loaded, &HashMap::new());
    assert_eq!(env["UV_INDEX_URL"], "https://pypi.tuna.tsinghua.edu.cn/simple");
    assert_eq!(env["PIP_INDEX_URL"], "https://pypi.tuna.tsinghua.edu.cn/simple");
    assert_eq!(env["NPM_CONFIG_REGISTRY"], "https://registry.npmmirror.com");
    assert_eq!(
        env["UV_PYTHON_INSTALL_MIRROR"],
        "https://registry.npmmirror.com/-/binary/python-build-standalone/"
    );

    // 3. Verify resolve_git_clone_url applies github_proxy_prefix end-to-end and fails cleanly without orphan sandbox.
    let gh_err = client
        .call(
            "import_source",
            json!({
                "source_type": "git",
                "url": "https://github.com/org/offline-m4-repo.git"
            }),
        )
        .await
        .unwrap_err();
    assert!(
        gh_err.to_string().contains("git clone failed"),
        "expected crisp git clone error, got: {gh_err}"
    );
    {
        let recorded = proxy_targets.lock().unwrap();
        assert!(
            recorded
                .iter()
                .any(|t| t.starts_with("/https://github.com/org/offline-m4-repo.git")),
            "github_proxy_prefix was not applied to clone URL; recorded targets: {recorded:?}"
        );
    }

    // 4. Verify unreachable loopback git clone fails cleanly without orphan sandbox directories.
    let closed_port = closed_loopback_port();
    let offline_git_err = client
        .call(
            "import_source",
            json!({
                "source_type": "git",
                "url": format!("http://127.0.0.1:{closed_port}/unreachable.git")
            }),
        )
        .await
        .unwrap_err();
    assert!(
        offline_git_err.to_string().contains("git clone failed"),
        "expected crisp offline git clone error, got: {offline_git_err}"
    );
    let sandboxes_dir = fictil_root.sandboxes_dir();
    let orphan_count = if sandboxes_dir.is_dir() {
        fs::read_dir(&sandboxes_dir).unwrap().count()
    } else {
        0
    };
    assert_eq!(orphan_count, 0, "failed git clones left orphan sandbox directories");
    let apps = client.call("list_apps", json!({})).await.unwrap();
    assert!(apps["apps"].as_array().unwrap().is_empty());

    // 5. Verify offline RuntimeManager download fails cleanly with no partial install or leftover temp dirs.
    let offline_catalog = RuntimeCatalog::from_assets(vec![RuntimeAsset {
        kind: RuntimeKind::Node,
        version: "22.14.0".into(),
        urls_global: vec![format!("http://127.0.0.1:{closed_port}/node-global.zip")],
        urls_china: vec![format!("http://127.0.0.1:{closed_port}/node-china.zip")],
        sha256: "0".repeat(64),
        archive_type: ArchiveType::Zip,
        binary_rel_path: "node.exe".into(),
    }]);
    let rm = RuntimeManager::new(fictil_root.clone(), offline_catalog);
    let rm_err = rm
        .ensure_runtime_with_config(
            RuntimeKind::Node,
            MirrorPreset::China,
            &loaded.mirror_config,
            None,
        )
        .await
        .unwrap_err();
    let rm_err_str = rm_err.to_string();
    assert!(
        rm_err_str.contains("node-china.zip") && rm_err_str.contains("node-global.zip"),
        "expected error listing attempted china & global offline URLs, got: {rm_err_str}"
    );
    assert!(rm.resolve_installed(RuntimeKind::Node).is_none());
    assert!(
        !fictil_root.runtimes_dir().join("node").exists(),
        "failed runtime download left partial runtimes/node directory"
    );
    let temp_leftovers = if fictil_root.temp_dir().is_dir() {
        fs::read_dir(fictil_root.temp_dir()).unwrap().count()
    } else {
        0
    };
    assert_eq!(temp_leftovers, 0, "failed runtime download left staging temp directories");

    shutdown_daemon(client, daemon, daemon_pid).await;
    proxy_task.abort();
}
