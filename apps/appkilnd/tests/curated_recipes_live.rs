//! Real-machine live end-to-end verification for AppKiln's 2 blank templates and
//! 7 curated open-source recipes.
//!
//! All tests are marked `#[ignore]` so `cargo test --workspace` stays 100% offline.
//! To share downloaded portable runtimes (`uv`, `node`, `pnpm`, `git`) and store caches
//! across runs without touching your real Desktop/Start Menu or `%LOCALAPPDATA%\AppKiln`,
//! set `APPKILN_LIVE_VERIFY_ROOT` (must be a short pure-ASCII path, e.g. `D:\ak-verify`):
//!
//! ```powershell
//! cargo build --bins
//! $env:APPKILN_LIVE_VERIFY_ROOT = "D:\ak-verify"
//! cargo test -p appkilnd --test curated_recipes_live -- --ignored --nocapture --test-threads=1
//! ```

use kiln_core::AppKind;
use kiln_host::{is_generated_fallback_icon, read_shortcut_info};
use kiln_ipc::IpcClient;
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
    PathBuf::from(env!("CARGO_BIN_EXE_appkilnd")).with_file_name("appkiln-launcher.exe")
}

fn unique_pipe(tag: &str) -> String {
    format!(r"\\.\pipe\appkilnd-live-{tag}-{}", uuid::Uuid::new_v4())
}

fn normalize_path_cmp(p: &Path) -> String {
    let resolved = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = resolved.to_string_lossy().into_owned();
    let trimmed = s
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| s.strip_prefix(r"\\?\").map(str::to_string))
        .unwrap_or(s);
    trimmed.to_ascii_lowercase()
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

fn gateway_client(gateway_port: u16) -> reqwest::Client {
    reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{gateway_port}")).unwrap())
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap()
}

fn spawn_daemon(pipe: &str, root: &Path, desktop_dir: &Path, start_menu_dir: &Path) -> DaemonGuard {
    let child = Command::new(env!("CARGO_BIN_EXE_appkilnd"))
        .args([
            "--pipe",
            pipe,
            "--kiln-root",
            &root.to_string_lossy(),
            "--shortcut-desktop-dir",
            &desktop_dir.to_string_lossy(),
            "--shortcut-start-menu-dir",
            &start_menu_dir.to_string_lossy(),
            "--idle-secs",
            "30",
        ])
        .spawn()
        .expect("failed to spawn appkilnd");
    DaemonGuard { child }
}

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

async fn shutdown_daemon(mut client: IpcClient, daemon: DaemonGuard, daemon_pid: u32) {
    let _ = client.call("shutdown", json!({})).await;
    drop(client);
    assert!(
        wait_for_pid_exit(daemon_pid, Duration::from_secs(10)).await,
        "appkilnd pid {daemon_pid} did not exit cleanly"
    );
    daemon.wait_and_cleanup();
}

async fn start_mock_openai_upstream() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let _ = socket.read(&mut buf).await;
                let body = r#"{"object":"list","data":[{"id":"mock-live-model","object":"model"}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}/v1"), handle)
}

fn resolve_verify_root() -> (Option<tempfile::TempDir>, PathBuf) {
    if let Ok(raw) = std::env::var("APPKILN_LIVE_VERIFY_ROOT") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            fs::create_dir_all(&path).expect("failed to create APPKILN_LIVE_VERIFY_ROOT");
            return (None, path);
        }
    }
    let tmp = tempfile::tempdir().expect("failed to create tempdir");
    let root = tmp.path().join("Kiln");
    (Some(tmp), root)
}

struct LiveTarget {
    source_type: &'static str,
    id: &'static str,
    kind: AppKind,
    requires_secrets: bool,
    expects_static_build: bool,
    onboarding_timeout: Duration,
}

async fn verify_live_target(target: LiveTarget) {
    let start_all = Instant::now();
    println!(
        "\n========================================================================\n[live-verify] Starting {} ({}) kind={:?} static_build={}\n========================================================================",
        target.id, target.source_type, target.kind, target.expects_static_build
    );

    let launcher_exe = launcher_exe_path();
    assert!(
        launcher_exe.is_file(),
        "run `cargo build --bins` first so appkiln-launcher.exe exists at {}",
        launcher_exe.display()
    );

    let (_owned_root_tmp, root) = resolve_verify_root();
    let iso_tmp = tempfile::tempdir().expect("failed to create isolated shortcut tempdir");
    let desktop_dir = iso_tmp.path().join("Desktop");
    let start_menu_dir = iso_tmp.path().join("StartMenu");
    fs::create_dir_all(&desktop_dir).unwrap();
    fs::create_dir_all(&start_menu_dir).unwrap();

    let (mock_openai_url, mock_task) = start_mock_openai_upstream().await;
    let pipe = unique_pipe(target.id);
    let daemon = spawn_daemon(&pipe, &root, &desktop_dir, &start_menu_dir);
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(10))
        .await
        .expect("connect to appkilnd");

    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    let gateway_port = status["gateway_port"].as_u64().unwrap() as u16;
    let http = gateway_client(gateway_port);

    // Optional mirror preset override (e.g. APPKILN_LIVE_MIRROR_PRESET=china).
    let mirror_preset = std::env::var("APPKILN_LIVE_MIRROR_PRESET")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "global" | "china"))
        .unwrap_or_else(|| "global".into());

    // Configure an OpenAI-compatible mock provider for BYOK-capable recipes, and
    // explicitly reset AI config to empty for non-secret targets so a prior test's
    // closed mock port never lingers in shared `settings.json`.
    let mut settings_patch = json!({
        "mirrorPreset": mirror_preset,
        "inheritSystemProxy": true,
    });
    if target.requires_secrets {
        settings_patch["ai"] = json!({
            "provider": "openai_compatible",
            "model": "mock-live-model",
            "baseUrl": mock_openai_url,
        });
    } else {
        settings_patch["ai"] = json!({
            "activeProviderId": "",
            "activeModelId": "",
            "providers": [],
        });
    }
    client
        .call("update_settings", settings_patch)
        .await
        .expect("update_settings");
    if target.requires_secrets {
        client
            .call(
                "set_secret",
                json!({ "key": "OPENAI_API_KEY", "value": "sk-live-verify-dummy-key-123456" }),
            )
            .await
            .expect("set_secret");
    }

    // 1. Import template or curated recipe from real GitHub upstream.
    let import_params = if target.source_type == "template" {
        json!({ "source_type": "template", "template_id": target.id })
    } else {
        json!({ "source_type": "recipe", "recipe_id": target.id })
    };
    println!("[live-verify][{}] Calling import_source...", target.id);
    let import_res = client
        .call("import_source", import_params)
        .await
        .unwrap_or_else(|e| panic!("[{}] import_source failed: {e}", target.id));
    let app_id = import_res["app_id"]
        .as_str()
        .expect("import_source app_id")
        .to_string();
    let job_id = import_res["job_id"]
        .as_str()
        .expect("import_source job_id")
        .to_string();
    println!(
        "[live-verify][{}] Imported app_id={app_id} job_id={job_id}",
        target.id
    );

    // 2. Poll onboarding job until Ready (auto-submitting BYOK secrets and yellow
    // start/setup approvals just as a user confirms them in Studio).
    let mut last_phase = String::new();
    let mut submitted_secrets = false;
    let mut approved_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let poll_start = Instant::now();
    let final_job = loop {
        let job = client
            .call("get_onboarding_job", json!({ "job_id": job_id }))
            .await
            .expect("get_onboarding_job");
        let phase = job["phase"]["phase"].as_str().unwrap_or("unknown");
        if phase != last_phase {
            println!(
                "[live-verify][{}] phase={} ({:.1}s)",
                target.id,
                phase,
                poll_start.elapsed().as_secs_f32()
            );
            last_phase = phase.to_string();
        }

        if let Some(approval) = job.get("pending_approval").filter(|v| v.is_object()) {
            if let Some(approval_id) = approval.get("id").and_then(Value::as_str) {
                if approved_ids.insert(approval_id.to_string()) {
                    let raw_cmd = approval
                        .get("raw_command")
                        .and_then(Value::as_str)
                        .unwrap_or("<unknown>");
                    println!(
                        "[live-verify][{}] Approving yellow command ({approval_id}): {raw_cmd}",
                        target.id
                    );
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
                        .unwrap_or_else(|e| {
                            panic!("[{}] respond_approval failed: {e}", target.id)
                        });
                }
            }
        }

        if phase == "awaiting_secrets" && !submitted_secrets {
            println!(
                "[live-verify][{}] Submitting BYOK proxy authorization...",
                target.id
            );
            let sub = client
                .call(
                    "submit_app_secrets",
                    json!({
                        "app_id": app_id,
                        "job_id": job_id,
                        "secrets": {},
                        "enable_byok_proxy": true,
                    }),
                )
                .await
                .unwrap_or_else(|e| panic!("[{}] submit_app_secrets failed: {e}", target.id));
            assert_eq!(sub["byok_proxy_enabled"], true);
            submitted_secrets = true;
        }

        if matches!(phase, "ready" | "failed" | "cancelled" | "unsupported") {
            break job;
        }
        assert!(
            poll_start.elapsed() < target.onboarding_timeout,
            "[{}] onboarding timed out after {:?} in phase '{}'; job={}",
            target.id,
            target.onboarding_timeout,
            phase,
            job
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };

    let final_phase = final_job["phase"]["phase"].as_str().unwrap_or("");
    if final_phase != "ready" {
        let logs = client
            .call("get_app_logs", json!({ "app_id": app_id, "tail_lines": 120 }))
            .await
            .unwrap_or(Value::Null);
        let _ = client.call("uninstall_app", json!({ "app_id": app_id })).await;
        shutdown_daemon(client, daemon, daemon_pid).await;
        mock_task.abort();
        panic!(
            "[{}] onboarding did not reach ready (got '{final_phase}'): error={:?}\njob={}\nlogs={}",
            target.id,
            final_job["error"],
            final_job,
            logs
        );
    }

    // 3. Verify launch & HTTP/window readiness in Draft state.
    println!("[live-verify][{}] Launching in Draft state...", target.id);
    let draft_launch = client
        .call("launch_app", json!({ "app_id": app_id, "open_window": false }))
        .await
        .unwrap_or_else(|e| panic!("[{}] draft launch_app failed: {e}", target.id));
    println!(
        "[live-verify][{}] Draft launch result: {draft_launch}",
        target.id
    );

    if target.kind == AppKind::Web {
        let origin = format!("http://{app_id}.kiln.local/");
        let resp = http
            .get(&origin)
            .send()
            .await
            .unwrap_or_else(|e| panic!("[{}] HTTP GET {origin} failed: {e}", target.id));
        let status_code = resp.status();
        let body = resp.text().await.unwrap_or_default();
        println!(
            "[live-verify][{}] Draft HTTP {origin} -> {} ({} bytes)",
            target.id,
            status_code,
            body.len()
        );
        assert!(
            status_code.is_success(),
            "[{}] expected 2xx from {origin}, got {status_code}",
            target.id
        );
        assert!(
            !body.trim().is_empty(),
            "[{}] expected non-empty HTTP response body from {origin}",
            target.id
        );
    } else {
        // Give native GUI process a brief moment to stay healthy before stopping.
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    client
        .call("stop_app", json!({ "app_id": app_id }))
        .await
        .expect("stop_app before install");

    // 4. Host-managed install (static build if configured, icon extraction, v1 tag, shortcuts).
    println!("[live-verify][{}] Running install_app...", target.id);
    let installed = client
        .call(
            "install_app",
            json!({
                "app_id": app_id,
                "create_desktop_shortcut": true,
                "create_start_menu_shortcut": true,
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("[{}] install_app failed: {e}", target.id));
    println!("[live-verify][{}] install_app result: {installed}", target.id);

    assert_eq!(installed["app"]["state"], "installed");
    assert_eq!(installed["installed_tag"], "v1");
    assert_eq!(
        installed["static_built"],
        json!(target.expects_static_build),
        "[{}] static_built mismatch: {installed}",
        target.id
    );

    let sandbox_dir = root.join("sandboxes").join(&app_id);
    let icon_path = sandbox_dir.join(".kiln").join("icon.ico");
    assert!(icon_path.is_file(), "[{}] missing icon.ico", target.id);
    let is_fallback_icon = is_generated_fallback_icon(&sandbox_dir, &app_id);
    println!(
        "[live-verify][{}] icon.ico ready (fallback_emblem={is_fallback_icon})",
        target.id
    );

    let desktop_lnks = list_lnk_files(&desktop_dir);
    let start_menu_lnks = list_lnk_files(&start_menu_dir);
    assert_eq!(desktop_lnks.len(), 1, "[{}] expected 1 desktop .lnk", target.id);
    assert_eq!(
        start_menu_lnks.len(),
        1,
        "[{}] expected 1 start menu .lnk",
        target.id
    );
    let expected_aumid = format!("AppKiln.App.{app_id}");
    for lnk in [&desktop_lnks[0], &start_menu_lnks[0]] {
        let info = read_shortcut_info(lnk).expect("read_shortcut_info");
        assert_eq!(
            normalize_path_cmp(&info.target_path),
            normalize_path_cmp(&launcher_exe),
            "[{}] shortcut target mismatch",
            target.id
        );
        assert_eq!(info.arguments.trim(), format!("--app {app_id}"));
        assert_eq!(info.aumid.as_deref(), Some(expected_aumid.as_str()));
    }

    // 5. Launch installed app via real appkiln-launcher.exe (--no-ui) and verify serving.
    println!(
        "[live-verify][{}] Launching via appkiln-launcher.exe...",
        target.id
    );
    let launcher_out = Command::new(&launcher_exe)
        .args(["--app", &app_id, "--pipe", &pipe, "--no-ui"])
        .output()
        .expect("spawn appkiln-launcher");
    assert!(
        launcher_out.status.success(),
        "[{}] appkiln-launcher failed: stdout={} stderr={}",
        target.id,
        String::from_utf8_lossy(&launcher_out.stdout),
        String::from_utf8_lossy(&launcher_out.stderr)
    );

    if target.kind == AppKind::Web {
        let origin = format!("http://{app_id}.kiln.local/");
        let resp = http
            .get(&origin)
            .send()
            .await
            .unwrap_or_else(|e| panic!("[{}] Installed HTTP GET {origin} failed: {e}", target.id));
        let status_code = resp.status();
        let body = resp.text().await.unwrap_or_default();
        println!(
            "[live-verify][{}] Installed HTTP {origin} -> {} ({} bytes)",
            target.id,
            status_code,
            body.len()
        );
        assert!(
            status_code.is_success(),
            "[{}] expected 2xx after install from {origin}, got {status_code}",
            target.id
        );
        assert!(!body.trim().is_empty());
    } else {
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    client
        .call("stop_app", json!({ "app_id": app_id }))
        .await
        .expect("stop_app after installed launch");

    // 6. Zero-residue uninstall verification.
    println!("[live-verify][{}] Running uninstall_app...", target.id);
    let uninstalled = client
        .call("uninstall_app", json!({ "app_id": app_id }))
        .await
        .unwrap_or_else(|e| panic!("[{}] uninstall_app failed: {e}", target.id));
    println!("[live-verify][{}] uninstall_app result: {uninstalled}", target.id);

    assert!(
        !sandbox_dir.exists(),
        "[{}] sandbox dir still exists after uninstall: {}",
        target.id,
        sandbox_dir.display()
    );
    assert!(
        list_lnk_files(&desktop_dir).is_empty(),
        "[{}] desktop .lnk survived uninstall",
        target.id
    );
    assert!(
        list_lnk_files(&start_menu_dir).is_empty(),
        "[{}] start menu .lnk survived uninstall",
        target.id
    );

    let apps_after = client.call("list_apps", json!({})).await.unwrap();
    let still_listed = apps_after["apps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["id"].as_str() == Some(app_id.as_str()));
    assert!(!still_listed, "[{}] app still in registry after uninstall", target.id);

    shutdown_daemon(client, daemon, daemon_pid).await;
    mock_task.abort();

    println!(
        "[live-verify][{}] PASSED end-to-end in {:.1}s!",
        target.id,
        start_all.elapsed().as_secs_f32()
    );
}

#[tokio::test]
#[ignore = "live template verification; run via scripts/verify-recipes-live.ps1"]
async fn live_template_blank_web_vite() {
    verify_live_target(LiveTarget {
        source_type: "template",
        id: "blank-web-vite",
        kind: AppKind::Web,
        requires_secrets: false,
        expects_static_build: true,
        onboarding_timeout: Duration::from_secs(300),
    })
    .await;
}

#[tokio::test]
#[ignore = "live template verification; run via scripts/verify-recipes-live.ps1"]
async fn live_template_blank_python_gui() {
    verify_live_target(LiveTarget {
        source_type: "template",
        id: "blank-python-gui",
        kind: AppKind::NativeGui,
        requires_secrets: false,
        expects_static_build: false,
        onboarding_timeout: Duration::from_secs(300),
    })
    .await;
}

#[tokio::test]
#[ignore = "live curated recipe verification; run via scripts/verify-recipes-live.ps1"]
async fn live_recipe_omni_tools() {
    verify_live_target(LiveTarget {
        source_type: "recipe",
        id: "omni-tools",
        kind: AppKind::Web,
        requires_secrets: false,
        expects_static_build: true,
        onboarding_timeout: Duration::from_secs(600),
    })
    .await;
}

#[tokio::test]
#[ignore = "live curated recipe verification; run via scripts/verify-recipes-live.ps1"]
async fn live_recipe_mermaid_live_editor() {
    verify_live_target(LiveTarget {
        source_type: "recipe",
        id: "mermaid-live-editor",
        kind: AppKind::Web,
        requires_secrets: false,
        expects_static_build: true,
        onboarding_timeout: Duration::from_secs(600),
    })
    .await;
}

#[tokio::test]
#[ignore = "live curated recipe verification; run via scripts/verify-recipes-live.ps1"]
async fn live_recipe_excalidraw() {
    verify_live_target(LiveTarget {
        source_type: "recipe",
        id: "excalidraw",
        kind: AppKind::Web,
        requires_secrets: false,
        expects_static_build: false,
        onboarding_timeout: Duration::from_secs(600),
    })
    .await;
}

#[tokio::test]
#[ignore = "live curated recipe verification; run via scripts/verify-recipes-live.ps1"]
async fn live_recipe_flatnotes() {
    verify_live_target(LiveTarget {
        source_type: "recipe",
        id: "flatnotes",
        kind: AppKind::Web,
        requires_secrets: false,
        expects_static_build: false,
        onboarding_timeout: Duration::from_secs(600),
    })
    .await;
}

#[tokio::test]
#[ignore = "live curated recipe verification; run via scripts/verify-recipes-live.ps1"]
async fn live_recipe_nextchat() {
    verify_live_target(LiveTarget {
        source_type: "recipe",
        id: "nextchat",
        kind: AppKind::Web,
        requires_secrets: true,
        expects_static_build: false,
        onboarding_timeout: Duration::from_secs(600),
    })
    .await;
}

#[tokio::test]
#[ignore = "live curated recipe verification; run via scripts/verify-recipes-live.ps1"]
async fn live_recipe_streamlit_llm_examples() {
    verify_live_target(LiveTarget {
        source_type: "recipe",
        id: "streamlit-llm-examples",
        kind: AppKind::Web,
        requires_secrets: true,
        expects_static_build: false,
        onboarding_timeout: Duration::from_secs(600),
    })
    .await;
}

#[tokio::test]
#[ignore = "live curated recipe verification; run via scripts/verify-recipes-live.ps1"]
async fn live_recipe_customtkinter_showcase() {
    verify_live_target(LiveTarget {
        source_type: "recipe",
        id: "customtkinter-showcase",
        kind: AppKind::NativeGui,
        requires_secrets: false,
        expects_static_build: false,
        onboarding_timeout: Duration::from_secs(600),
    })
    .await;
}

#[tokio::test]
#[ignore = "live curated recipe verification; run via scripts/verify-recipes-live.ps1"]
async fn live_recipe_regex_vis() {
    verify_live_target(LiveTarget {
        source_type: "recipe",
        id: "regex-vis",
        kind: AppKind::Web,
        requires_secrets: false,
        expects_static_build: true,
        onboarding_timeout: Duration::from_secs(600),
    })
    .await;
}

#[tokio::test]
#[ignore = "live curated recipe verification; run via scripts/verify-recipes-live.ps1"]
async fn live_recipe_svgomg() {
    verify_live_target(LiveTarget {
        source_type: "recipe",
        id: "svgomg",
        kind: AppKind::Web,
        requires_secrets: false,
        expects_static_build: true,
        onboarding_timeout: Duration::from_secs(600),
    })
    .await;
}

#[tokio::test]
#[ignore = "live curated recipe verification; run via scripts/verify-recipes-live.ps1"]
async fn live_recipe_datasette() {
    verify_live_target(LiveTarget {
        source_type: "recipe",
        id: "datasette",
        kind: AppKind::Web,
        requires_secrets: false,
        expects_static_build: false,
        onboarding_timeout: Duration::from_secs(600),
    })
    .await;
}

#[tokio::test]
#[ignore = "live curated recipe verification; run via scripts/verify-recipes-live.ps1"]
async fn live_recipe_sqlite_web() {
    verify_live_target(LiveTarget {
        source_type: "recipe",
        id: "sqlite-web",
        kind: AppKind::Web,
        requires_secrets: false,
        expects_static_build: false,
        onboarding_timeout: Duration::from_secs(600),
    })
    .await;
}

#[tokio::test]
#[ignore = "live curated recipe verification; run via scripts/verify-recipes-live.ps1"]
async fn live_recipe_icones() {
    verify_live_target(LiveTarget {
        source_type: "recipe",
        id: "icones",
        kind: AppKind::Web,
        requires_secrets: false,
        expects_static_build: true,
        onboarding_timeout: Duration::from_secs(600),
    })
    .await;
}

#[tokio::test]
#[ignore = "live curated recipe verification; run via scripts/verify-recipes-live.ps1"]
async fn live_recipe_ttkbootstrap_showcase() {
    verify_live_target(LiveTarget {
        source_type: "recipe",
        id: "ttkbootstrap-showcase",
        kind: AppKind::NativeGui,
        requires_secrets: false,
        expects_static_build: false,
        onboarding_timeout: Duration::from_secs(600),
    })
    .await;
}
