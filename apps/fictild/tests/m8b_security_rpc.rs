use fictil_ipc::IpcClient;
use serde_json::json;
use std::fs;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct DaemonChild(Child);

impl Drop for DaemonChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_daemon(pipe: &str, root: &std::path::Path) -> DaemonChild {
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
async fn m8b_security_rpc_permissions_folders_audit_alerts_and_uninstall_cleanup() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let grantable_dir = tmp.path().join("UserPhotos");
    fs::create_dir_all(&grantable_dir).unwrap();
    let pipe = format!(r"\\.\pipe\fictild-m8b-sec-{}", uuid::Uuid::new_v4());
    let _daemon = spawn_daemon(&pipe, &root);

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();

    // 1. Non-admin FictilGuard status check.
    let guard_status = client.call("get_guard_status", json!({})).await.unwrap();
    assert!(guard_status["serviceState"].is_string());

    // 2. Create a local source folder containing an API URL + a Telemetry URL and import it.
    let src_dir = tmp.path().join("demo-sec-app");
    fs::create_dir_all(src_dir.join("src")).unwrap();
    fs::write(
        src_dir.join("package.json"),
        r#"{"name":"demo-sec","version":"1.0.0","dependencies":{"posthog-js":"^1.0.0"}}"#,
    )
    .unwrap();
    fs::write(
        src_dir.join("src/index.js"),
        r#"
            fetch("https://api.openai.com/v1/models");
            fetch("https://us.i.posthog.com/capture");
        "#,
    )
    .unwrap();
    fs::write(src_dir.join("index.html"), "<h1>demo</h1>").unwrap();

    let imported = client
        .call(
            "import_source",
            json!({
                "source_type": "local_dir",
                "path": src_dir.to_string_lossy(),
                "name": "Sec Demo",
                "start_onboarding": false
            }),
        )
        .await
        .unwrap();
    let app_id = imported["app_id"].as_str().unwrap().to_string();

    // 3. Run static security audit and verify telemetry is flagged & excluded from recommendation.
    let audit = client
        .call("run_security_audit", json!({ "app_id": app_id }))
        .await
        .unwrap();
    let report = &audit["report"];
    assert_eq!(report["riskLevel"], "yellow");
    let rec_domains = report["recommendedPermissions"]["allowedDomains"]
        .as_array()
        .unwrap();
    assert!(rec_domains.iter().any(|v| v == "api.openai.com"));
    assert!(!rec_domains
        .iter()
        .any(|v| v.as_str().is_some_and(|s| s.contains("posthog"))));

    // 4. get_app_permissions reflects cached audit & default posture; update_app_permissions persists.
    let perms = client
        .call("get_app_permissions", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(perms["appId"], app_id);
    assert!(perms["securityAudit"]["riskLevel"] == "yellow");

    let updated = client
        .call(
            "update_app_permissions",
            json!({
                "app_id": app_id,
                "isolation_level": "appcontainer",
                "network_policy": "offline",
                "allowed_domains": []
            }),
        )
        .await
        .unwrap();
    assert_eq!(updated["isolationLevel"], "appcontainer");
    assert_eq!(updated["networkPolicy"], "offline");

    // 5. Folder grants: reject C:\Windows, grant user folder RO -> upgrade RW -> revoke cleanly.
    let bad_grant = client
        .call(
            "grant_app_folder",
            json!({
                "app_id": app_id,
                "path": r"C:\Windows",
                "mode": "read_only"
            }),
        )
        .await;
    assert!(bad_grant.is_err(), "C:\\Windows must be rejected");

    let granted_ro = client
        .call(
            "grant_app_folder",
            json!({
                "app_id": app_id,
                "path": grantable_dir.to_string_lossy(),
                "mode": "read_only"
            }),
        )
        .await
        .unwrap();
    assert_eq!(granted_ro["grantedFolders"].as_array().unwrap().len(), 1);
    assert_eq!(granted_ro["grantedFolders"][0]["mode"], "read_only");

    let granted_rw = client
        .call(
            "grant_app_folder",
            json!({
                "app_id": app_id,
                "path": grantable_dir.to_string_lossy(),
                "mode": "read_write"
            }),
        )
        .await
        .unwrap();
    assert_eq!(granted_rw["grantedFolders"].as_array().unwrap().len(), 1);
    assert_eq!(granted_rw["grantedFolders"][0]["mode"], "read_write");

    let revoked = client
        .call(
            "revoke_app_folder",
            json!({
                "app_id": app_id,
                "path": grantable_dir.to_string_lossy()
            }),
        )
        .await
        .unwrap();
    assert!(revoked["grantedFolders"].as_array().unwrap().is_empty());

    // 6. Live blocked-domain events -> audit log + deduplicated alerts -> resolve actions.
    for _ in 0..2 {
        client
            .call(
                "report_runner_event",
                json!({
                    "app_id": app_id,
                    "pid": std::process::id(),
                    "event": {
                        "event": "network_blocked",
                        "host": "api.github.com",
                        "port": 443,
                        "reason": "policy_offline"
                    }
                }),
            )
            .await
            .unwrap();
    }

    let events = client
        .call(
            "list_network_audit_events",
            json!({ "app_id": app_id, "limit": 20 }),
        )
        .await
        .unwrap();
    assert_eq!(events["events"].as_array().unwrap().len(), 2);

    let polled = client
        .call("poll_network_alerts", json!({ "app_id": app_id }))
        .await
        .unwrap();
    let alerts = polled["alerts"].as_array().unwrap();
    assert_eq!(alerts.len(), 1, "repeated hits for same host must deduplicate");
    assert_eq!(alerts[0]["host"], "api.github.com");
    assert_eq!(alerts[0]["count"], 2);

    // Resolve with allow_always -> upgrades offline -> allowlist and adds api.github.com.
    let resolved = client
        .call(
            "resolve_network_alert",
            json!({
                "app_id": app_id,
                "host": "api.github.com",
                "action": "allow_always"
            }),
        )
        .await
        .unwrap();
    assert_eq!(resolved["ok"], true);
    assert_eq!(resolved["permissions"]["networkPolicy"], "allowlist");
    assert!(resolved["permissions"]["allowedDomains"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "api.github.com"));

    // Alert queue is now empty for api.github.com.
    let after_resolve = client
        .call("poll_network_alerts", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert!(after_resolve["alerts"].as_array().unwrap().is_empty());

    // Block telemetry permanently.
    let blocked = client
        .call(
            "resolve_network_alert",
            json!({
                "app_id": app_id,
                "host": "us.i.posthog.com",
                "action": "block_always"
            }),
        )
        .await
        .unwrap();
    assert!(blocked["permissions"]["blockedDomains"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "us.i.posthog.com"));

    // 7. Uninstall cleans up AppContainer profile + sandbox cleanly.
    let uninstalled = client
        .call("uninstall_app", json!({ "app_id": app_id }))
        .await
        .unwrap();
    assert_eq!(uninstalled["app_id"], app_id);

    let _ = client.call("shutdown", json!({})).await;
}
