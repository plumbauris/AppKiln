use fictil_ipc::IpcClient;
use serde_json::json;
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct DaemonChild(Child);

impl Drop for DaemonChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_daemon(pipe: &str, root: &Path) -> DaemonChild {
    let child = Command::new(env!("CARGO_BIN_EXE_fictild"))
        .args([
            "--pipe",
            pipe,
            "--fictil-root",
            &root.to_string_lossy(),
            "--idle-secs",
            "60",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn fictild");
    DaemonChild(child)
}

#[tokio::test]
async fn m8c_rpc_toolchains_license_gate_uninstall_and_portable_exe_shell_e2e() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pipe = format!(r"\\.\pipe\fictild-m8c-rpc-{}", uuid::Uuid::new_v4());
    let _daemon = spawn_daemon(&pipe, &root);

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();

    // 1. list_toolchains returns full 12-item catalog with MSVC license flag.
    let list_res = client.call("list_toolchains", json!({})).await.unwrap();
    let toolchains = list_res["toolchains"].as_array().expect("toolchains array");
    assert!(
        toolchains.len() >= 12,
        "expected >= 12 toolchains, got {}",
        toolchains.len()
    );
    let msvc = toolchains
        .iter()
        .find(|t| t["id"] == "msvc")
        .expect("msvc entry");
    assert_eq!(msvc["requiresLicenseAcceptance"], true);
    assert!(msvc["licenseUrl"].as_str().is_some());

    // 2. ensure_toolchain on `msvc` without `license_accepted: true` must be rejected.
    let msvc_err = client
        .call("ensure_toolchain", json!({ "id": "msvc", "license_accepted": false }))
        .await
        .expect_err("msvc without license_accepted must fail");
    assert!(
        msvc_err.to_string().to_ascii_lowercase().contains("license"),
        "expected license error, got: {msvc_err}"
    );

    let go_ver = toolchains
        .iter()
        .find(|t| t["id"] == "go")
        .and_then(|t| t["version"].as_str())
        .expect("go version in catalog");

    // 3. Seed synthetic Go runtime & cache inside FictilRoot, measure via list_toolchains,
    //    then uninstall with clear_cache=true and confirm bytes reclaimed.
    let go_bin_dir = root.join("runtimes").join("go").join("bin");
    let go_mod_dir = root.join("store").join("go");
    fs::create_dir_all(&go_bin_dir).unwrap();
    fs::create_dir_all(&go_mod_dir).unwrap();
    fs::write(go_bin_dir.join("go.exe"), vec![b'G'; 4096]).unwrap();
    fs::write(
        root.join("runtimes").join("go").join(".version"),
        go_ver,
    )
    .unwrap();
    fs::write(go_mod_dir.join("pkg.zip"), vec![b'M'; 8192]).unwrap();

    let list_after_seed = client.call("list_toolchains", json!({})).await.unwrap();
    let go_entry = list_after_seed["toolchains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "go")
        .unwrap();
    assert_eq!(go_entry["installed"], true);
    assert!(go_entry["diskBytes"].as_u64().unwrap() >= 4096);
    assert!(go_entry["cacheBytes"].as_u64().unwrap() >= 8192);

    let uninst = client
        .call(
            "uninstall_toolchain",
            json!({ "id": "go", "clear_cache": true }),
        )
        .await
        .unwrap();
    assert_eq!(uninst["ok"], true);
    assert!(uninst["reclaimedBytes"].as_u64().unwrap() >= 4096 + 8192);
    assert_eq!(uninst["status"]["installed"], false);
    assert_eq!(uninst["status"]["diskBytes"], 0);
    assert_eq!(uninst["status"]["cacheBytes"], 0);

    // 4. inspect_portable_exe on real Windows cmd.exe.
    let cmd_exe = r"C:\Windows\System32\cmd.exe";
    let inspect = client
        .call("inspect_portable_exe", json!({ "path": cmd_exe }))
        .await
        .unwrap();
    assert_eq!(inspect["metadata"]["subsystem"], "console");
    assert_eq!(inspect["metadata"]["is64bit"], true);
    assert_eq!(inspect["metadata"]["requiresAdmin"], false);

    // 5. import_source(portable_exe) with CLI Web Shell -> immediate Ready + live HTTP test!
    let imported_cli = client
        .call(
            "import_source",
            json!({
                "source_type": "portable_exe",
                "path": cmd_exe,
                "name": "M8C Live CLI Shell",
                "wrap_cli_with_web_shell": true
            }),
        )
        .await
        .unwrap();
    assert_eq!(imported_cli["immediate"], true);
    let cli_app_id = imported_cli["app_id"].as_str().unwrap().to_string();

    // Verify default permissions were seeded as AppContainer + Offline.
    let perms = client
        .call("get_app_permissions", json!({ "app_id": cli_app_id }))
        .await
        .unwrap();
    assert_eq!(perms["isolationLevel"], "appcontainer");
    assert_eq!(perms["networkPolicy"], "offline");

    // Launch the CLI Web Shell (headless, open_window=false) and call `/api/info` & `/api/run`
    // through Fictil's real local gateway!
    let launched = client
        .call(
            "launch_app",
            json!({ "app_id": cli_app_id, "open_window": false }),
        )
        .await
        .unwrap();
    let origin = launched["origin"].as_str().expect("web shell origin");
    assert!(origin.contains(".fictil.local"));

    let status = client.call("get_status", json!({})).await.unwrap();
    let gw_port = status["gateway_port"].as_u64().expect("gateway_port") as u16;
    let host_header = format!("{cli_app_id}.fictil.local");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let info: serde_json::Value = http
        .get(format!("http://127.0.0.1:{gw_port}/api/info"))
        .header("Host", &host_header)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["ok"], true);
    assert_eq!(info["exeName"], "cmd.exe");

    let run_res: serde_json::Value = http
        .post(format!("http://127.0.0.1:{gw_port}/api/run"))
        .header("Host", &host_header)
        .json(&json!({ "args": ["/C", "echo", "M8C_ZERO_SHELL_OK"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(run_res["exitCode"], 0);
    assert!(
        run_res["stdout"]
            .as_str()
            .unwrap_or("")
            .contains("M8C_ZERO_SHELL_OK"),
        "unexpected stdout: {run_res}"
    );

    // Stop and cleanly uninstall.
    client
        .call("stop_app", json!({ "app_id": cli_app_id }))
        .await
        .unwrap();
    client
        .call("uninstall_app", json!({ "app_id": cli_app_id }))
        .await
        .unwrap();
}
