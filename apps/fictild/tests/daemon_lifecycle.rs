use fictil_ipc::IpcClient;
use serde_json::json;
use std::fs;
use std::process::Command;
use std::time::Duration;

fn launcher_bin_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_BIN_EXE_fictild")).with_file_name("fictil-launcher.exe")
}

async fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if !fictil_sandbox::is_pid_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    !fictil_sandbox::is_pid_alive(pid)
}

#[tokio::test]
async fn launcher_auto_spawns_daemon_serves_rpc_and_gateway_then_exits_when_idle() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pipe = format!(r"\\.\pipe\fictild-lifecycle-{}", uuid::Uuid::new_v4());
    let daemon_bin = env!("CARGO_BIN_EXE_fictild");
    let launcher_bin = launcher_bin_path();

    // 1. Run launcher --ping-only against non-running pipe -> must silently spawn fictild
    let out = Command::new(&launcher_bin)
        .args([
            "--pipe",
            &pipe,
            "--daemon-bin",
            daemon_bin,
            "--fictil-root",
            &root.to_string_lossy(),
            "--idle-secs",
            "2",
            "--ping-only",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "launcher stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 2. Connect directly, verify status & live PAC endpoint
    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    let pac_url = status["pac_url"].as_str().unwrap();
    let pac = reqwest::get(pac_url).await.unwrap().text().await.unwrap();
    assert!(pac.contains(".fictil.local"));
    drop(client);

    // 3. With zero active clients/apps, daemon must auto-exit shortly after 2s idle timeout
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(
        !fictil_sandbox::is_pid_alive(daemon_pid),
        "daemon pid {daemon_pid} did not auto-exit"
    );
}

#[tokio::test]
async fn unconfigured_daemon_supports_full_m0_rpc_surface_and_idle_guards() {
    let tmp = tempfile::tempdir().unwrap();
    let fake_local_app_data = tmp.path().join("LocalAppData");
    let root = tmp.path().join("Fictil");
    let static_dir = tmp.path().join("static-app");
    fs::create_dir_all(&static_dir).unwrap();
    fs::write(static_dir.join("index.html"), "<h1>hello-fictil</h1>").unwrap();

    let pipe = format!(r"\\.\pipe\fictild-rpc-{}", uuid::Uuid::new_v4());
    let daemon_bin = env!("CARGO_BIN_EXE_fictild");

    let mut child = Command::new(daemon_bin)
        .env("LOCALAPPDATA", &fake_local_app_data)
        .args(["--pipe", &pipe, "--idle-secs", "1"])
        .spawn()
        .unwrap();

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();

    let pong = client.call("ping", json!({})).await.unwrap();
    assert_eq!(pong["pong"], true);

    let initial_status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = initial_status["pid"].as_u64().unwrap() as u32;
    let gateway_port = initial_status["gateway_port"].as_u64().unwrap() as u16;
    assert!(initial_status["fictil_root"].is_null());

    // Keep daemon alive across subsequent waits via active client registration.
    client
        .call("register_client", json!({ "client_id": "studio-test" }))
        .await
        .unwrap();

    // Unconfigured state rejects root-dependent RPCs cleanly.
    assert!(client.call("list_apps", json!({})).await.is_err());
    assert!(client.call("runtime_status", json!({})).await.is_err());
    assert!(client.call("list_secret_keys", json!({})).await.is_err());
    assert!(client
        .call("set_secret", json!({ "key": "OPENAI_API_KEY", "value": "sk-test-secret" }))
        .await
        .is_err());

    // First-run onboarding configures FictilRoot and persists bootstrap.json in LOCALAPPDATA.
    let configured = client
        .call("set_fictil_root", json!({ "root": root.to_string_lossy() }))
        .await
        .unwrap();
    assert_eq!(configured["fictil_root"].as_str(), Some(root.to_string_lossy().as_ref()));
    assert!(root.join("registry.db").is_file());
    assert!(root.join("shims").join("python").join("sitecustomize.py").is_file());
    assert!(fake_local_app_data.join("Fictil").join("bootstrap.json").is_file());

    // Partial update preserves defaults while enabling trayKeepAlive.
    let updated = client
        .call("update_settings", json!({ "trayKeepAlive": true }))
        .await
        .unwrap();
    assert_eq!(updated["trayKeepAlive"], true);
    assert_eq!(updated["idleExitSecs"], 10);
    let fetched = client.call("get_settings", json!({})).await.unwrap();
    assert_eq!(fetched["trayKeepAlive"], true);

    // Secrets are DPAPI-encrypted and list_secret_keys returns only key names.
    let secret_val = "sk-super-secret-value-12345";
    client
        .call("set_secret", json!({ "key": "OPENAI_API_KEY", "value": secret_val }))
        .await
        .unwrap();
    let keys = client.call("list_secret_keys", json!({})).await.unwrap();
    assert_eq!(keys["keys"], json!(["OPENAI_API_KEY"]));
    let raw_cipher = fs::read(root.join("config").join("secrets.dpapi")).unwrap();
    assert!(!raw_cipher.windows(secret_val.len()).any(|w| w == secret_val.as_bytes()));

    // Runtime status lists the 4 core runtimes; apps start empty.
    let runtimes = client.call("runtime_status", json!({})).await.unwrap();
    assert_eq!(runtimes["runtimes"].as_array().unwrap().len(), 4);
    let apps = client.call("list_apps", json!({})).await.unwrap();
    assert_eq!(apps["apps"], json!([]));

    // Register static route and fetch it through the live gateway proxy.
    client
        .call(
            "register_route",
            json!({
                "app_id": "demo-app",
                "static_dir": static_dir.to_string_lossy()
            }),
        )
        .await
        .unwrap();
    let http = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{gateway_port}")).unwrap())
        .build()
        .unwrap();
    let body = http
        .get("http://demo-app.fictil.local/")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("hello-fictil"));

    // Active client prevents auto-exit beyond idle timeout.
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert!(fictil_sandbox::is_pid_alive(daemon_pid));

    // Unregister client while trayKeepAlive is true -> still stays alive.
    let unreg = client
        .call("unregister_client", json!({ "client_id": "studio-test" }))
        .await
        .unwrap();
    assert_eq!(unreg["active_clients"], 0);
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert!(fictil_sandbox::is_pid_alive(daemon_pid));

    // Turning off trayKeepAlive allows idle auto-exit.
    client
        .call("update_settings", json!({ "trayKeepAlive": false }))
        .await
        .unwrap();
    drop(client);
    assert!(
        wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await,
        "daemon pid {daemon_pid} did not auto-exit after disabling trayKeepAlive"
    );
    let _ = child.wait();
}

#[tokio::test]
async fn explicit_fictil_root_skips_bootstrap_and_shutdown_rpc_exits_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let fake_local_app_data = tmp.path().join("LocalAppData");
    let root1 = tmp.path().join("FictilOne");
    let root2 = tmp.path().join("FictilTwo");
    let pipe = format!(r"\\.\pipe\fictild-shutdown-{}", uuid::Uuid::new_v4());
    let daemon_bin = env!("CARGO_BIN_EXE_fictild");

    let mut child = Command::new(daemon_bin)
        .env("LOCALAPPDATA", &fake_local_app_data)
        .args([
            "--pipe",
            &pipe,
            "--fictil-root",
            &root1.to_string_lossy(),
            "--idle-secs",
            "30",
        ])
        .spawn()
        .unwrap();

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();

    let status = client.call("get_status", json!({})).await.unwrap();
    let daemon_pid = status["pid"].as_u64().unwrap() as u32;
    assert_eq!(status["fictil_root"].as_str(), Some(root1.to_string_lossy().as_ref()));

    // Updating root on an explicit --fictil-root daemon must NOT touch host bootstrap.json.
    client
        .call("set_fictil_root", json!({ "root": root2.to_string_lossy() }))
        .await
        .unwrap();
    assert!(!fake_local_app_data.join("Fictil").join("bootstrap.json").exists());

    // Shutdown RPC must return a clean response before tearing down the pipe.
    let res = client.call("shutdown", json!({})).await.unwrap();
    assert_eq!(res["shutting_down"], true);
    drop(client);

    assert!(
        wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await,
        "daemon pid {daemon_pid} did not exit after shutdown RPC"
    );
    let _ = child.wait();
}

#[tokio::test]
async fn duplicate_daemon_on_same_pipe_fails_immediately_without_side_effects() {
    let tmp = tempfile::tempdir().unwrap();
    let root1 = tmp.path().join("FictilPrimary");
    let root2 = tmp.path().join("FictilDuplicate");
    let pipe = format!(r"\\.\pipe\fictild-dup-{}", uuid::Uuid::new_v4());
    let daemon_bin = env!("CARGO_BIN_EXE_fictild");

    let mut primary = Command::new(daemon_bin)
        .args([
            "--pipe",
            &pipe,
            "--fictil-root",
            &root1.to_string_lossy(),
            "--idle-secs",
            "15",
        ])
        .spawn()
        .unwrap();

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    let primary_pid = status["pid"].as_u64().unwrap() as u32;

    // A second daemon targeting the same pipe must fail on bind before touching root2.
    let dup_out = Command::new(daemon_bin)
        .args([
            "--pipe",
            &pipe,
            "--fictil-root",
            &root2.to_string_lossy(),
            "--idle-secs",
            "15",
        ])
        .output()
        .unwrap();
    assert!(!dup_out.status.success(), "duplicate daemon unexpectedly exited 0");
    assert!(
        !root2.exists(),
        "losing duplicate daemon created filesystem state at {}",
        root2.display()
    );

    // Primary daemon must remain healthy and unaffected.
    let status_after = client.call("get_status", json!({})).await.unwrap();
    assert_eq!(status_after["pid"].as_u64().unwrap() as u32, primary_pid);
    assert_eq!(
        status_after["fictil_root"].as_str(),
        Some(root1.to_string_lossy().as_ref())
    );

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(primary_pid, Duration::from_secs(4)).await);
    let _ = primary.wait();
}

#[tokio::test]
async fn launcher_reuses_warm_daemon_without_respawn_and_refreshes_idle_timer() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pipe = format!(r"\\.\pipe\fictild-warm-{}", uuid::Uuid::new_v4());
    let daemon_bin = env!("CARGO_BIN_EXE_fictild");
    let launcher_bin = launcher_bin_path();

    let mut daemon = Command::new(daemon_bin)
        .args([
            "--pipe",
            &pipe,
            "--fictil-root",
            &root.to_string_lossy(),
            "--idle-secs",
            "3",
        ])
        .spawn()
        .unwrap();

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;
    drop(client);

    // Wait halfway through idle window, then invoke launcher in --ping-only, default,
    // and --app (missing sandbox -> clean RPC error, no respawn, no dialog with --no-ui) modes.
    tokio::time::sleep(Duration::from_millis(1600)).await;
    for extra_args in [vec!["--ping-only"], vec![]] {
        let out = Command::new(&launcher_bin)
            .args(["--pipe", &pipe, "--daemon-bin", daemon_bin])
            .args(&extra_args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "launcher {:?} stderr: {}",
            extra_args,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let app_out = Command::new(&launcher_bin)
        .args([
            "--pipe",
            &pipe,
            "--daemon-bin",
            daemon_bin,
            "--app",
            "demo-app",
            "--no-ui",
        ])
        .output()
        .unwrap();
    assert!(
        !app_out.status.success(),
        "missing sandbox --app should return non-zero RPC error"
    );
    let app_stderr = String::from_utf8_lossy(&app_out.stderr);
    assert!(
        app_stderr.contains("sandbox not found"),
        "expected sandbox not found RPC error, got: {app_stderr}"
    );

    // Total elapsed since start is now >3s after sleeping 1.7s more, yet warm RPC
    // must have kept the exact same daemon PID alive without respawning.
    tokio::time::sleep(Duration::from_millis(1700)).await;
    assert!(fictil_sandbox::is_pid_alive(daemon_pid));

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(2))
        .await
        .unwrap();
    let status = client.call("get_status", json!({})).await.unwrap();
    assert_eq!(status["pid"].as_u64().unwrap() as u32, daemon_pid);

    client.call("shutdown", json!({})).await.unwrap();
    drop(client);
    assert!(wait_for_pid_exit(daemon_pid, Duration::from_secs(4)).await);
    let _ = daemon.wait();
}

#[tokio::test]
async fn registered_running_app_pid_keeps_daemon_alive_and_triggers_idle_exit_on_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pipe = format!(r"\\.\pipe\fictild-app-pid-{}", uuid::Uuid::new_v4());
    let daemon_bin = env!("CARGO_BIN_EXE_fictild");

    let mut daemon = Command::new(daemon_bin)
        .args([
            "--pipe",
            &pipe,
            "--fictil-root",
            &root.to_string_lossy(),
            "--idle-secs",
            "1",
        ])
        .spawn()
        .unwrap();

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    // Spawn a short-lived dummy runner process (~2s lifetime).
    let mut dummy_runner = Command::new("cmd")
        .args(["/C", "ping -n 3 127.0.0.1 >nul"])
        .spawn()
        .unwrap();
    let runner_pid = dummy_runner.id();

    let reg = client
        .call(
            "register_running_app",
            json!({ "app_id": "m0demo", "pid": runner_pid }),
        )
        .await
        .unwrap();
    assert_eq!(reg["app_id"], "m0demo");
    assert_eq!(reg["running_apps"], json!(["m0demo"]));
    drop(client);

    // Past idle_secs=1 while runner child is still alive -> daemon must stay up.
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert!(
        fictil_sandbox::is_pid_alive(daemon_pid),
        "daemon exited while registered running_app pid {runner_pid} was still alive"
    );

    let mut status_client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(2))
        .await
        .unwrap();
    let status = status_client.call("get_status", json!({})).await.unwrap();
    assert_eq!(status["running_apps"], json!(["m0demo"]));
    drop(status_client);

    // Wait for dummy runner to exit naturally, then confirm daemon releases running_apps and exits.
    let _ = dummy_runner.wait();
    assert!(
        wait_for_pid_exit(daemon_pid, Duration::from_secs(6)).await,
        "daemon pid {daemon_pid} did not auto-exit after running_app pid {runner_pid} exited"
    );
    let _ = daemon.wait();
}

#[tokio::test]
async fn dead_client_pid_is_pruned_and_triggers_idle_exit_without_unregister() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pipe = format!(r"\\.\pipe\fictild-client-pid-{}", uuid::Uuid::new_v4());
    let daemon_bin = env!("CARGO_BIN_EXE_fictild");

    let mut daemon = Command::new(daemon_bin)
        .args([
            "--pipe",
            &pipe,
            "--fictil-root",
            &root.to_string_lossy(),
            "--idle-secs",
            "1",
        ])
        .spawn()
        .unwrap();

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(3))
        .await
        .unwrap();
    let daemon_pid = client.call("get_status", json!({})).await.unwrap()["pid"]
        .as_u64()
        .unwrap() as u32;

    // Spawn a short-lived dummy Studio process (~2s lifetime) that exits without unregistering.
    let mut dummy_client = Command::new("cmd")
        .args(["/C", "ping -n 3 127.0.0.1 >nul"])
        .spawn()
        .unwrap();
    let client_pid = dummy_client.id();

    let reg = client
        .call(
            "register_client",
            json!({ "client_id": "studio-crash-test", "pid": client_pid }),
        )
        .await
        .unwrap();
    assert_eq!(reg["active_clients"], 1);
    assert_eq!(reg["pid"], client_pid);
    drop(client);

    // Past idle_secs=1 while dummy client is alive -> daemon stays alive.
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert!(
        fictil_sandbox::is_pid_alive(daemon_pid),
        "daemon exited while registered client pid {client_pid} was still alive"
    );

    // Once dummy client exits (simulating crash / Task Manager kill), daemon must prune & auto-exit.
    let _ = dummy_client.wait();
    assert!(
        wait_for_pid_exit(daemon_pid, Duration::from_secs(6)).await,
        "daemon pid {daemon_pid} did not auto-exit after dead client pid {client_pid} exited"
    );
    let _ = daemon.wait();
}
