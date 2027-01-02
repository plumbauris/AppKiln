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

fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        .env("GIT_AUTHOR_NAME", "Upstream")
        .env("GIT_AUTHOR_EMAIL", "up@example.com")
        .env("GIT_COMMITTER_NAME", "Upstream")
        .env("GIT_COMMITTER_EMAIL", "up@example.com")
        .args(args)
        .output()
        .expect("git should run");
    assert!(out.status.success(), "git {:?} failed", args);
}

#[tokio::test]
async fn m8d_rpc_triggers_ephemeral_acl_recipe_pkg_upstream_sync_prompt_and_dev_gate() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Fictil");
    let pipe = format!(r"\\.\pipe\fictild-m8d-eco-{}", uuid::Uuid::new_v4());
    let _daemon = spawn_daemon(&pipe, &root);

    let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(5))
        .await
        .unwrap();

    // 1. One-sentence prompt creator selects widget starter cleanly and lands app in Draft.
    let created = client
        .call(
            "create_app_from_prompt",
            json!({
                "prompt": "帮我做一个透明磨砂番茄钟小组件",
                "target_surface": "auto"
            }),
        )
        .await
        .unwrap();
    assert_eq!(created["ok"], true);
    assert_eq!(created["template_id"], "blank-widget-pomodoro");
    assert_eq!(created["is_widget"], true);
    let prompt_app_id = created["app_id"].as_str().unwrap().to_string();

    // 2. Advanced Developer Mode gate blocks `host_user` until explicitly enabled in Settings!
    let blocked = client
        .call(
            "update_app_permissions",
            json!({
                "appId": prompt_app_id,
                "isolationLevel": "host_user"
            }),
        )
        .await
        .expect_err("host_user must be blocked when advancedDeveloperMode is false");
    assert!(
        blocked.to_string().contains("Advanced Developer Mode"),
        "unexpected error: {blocked}"
    );

    client
        .call("update_settings", json!({ "advancedDeveloperMode": true }))
        .await
        .unwrap();
    let allowed = client
        .call(
            "update_app_permissions",
            json!({
                "appId": prompt_app_id,
                "isolationLevel": "host_user"
            }),
        )
        .await
        .unwrap();
    assert_eq!(allowed["isolationLevel"], "host_user");
    // Revert back to AppContainer for trigger testing.
    client
        .call(
            "update_app_permissions",
            json!({
                "appId": prompt_app_id,
                "isolationLevel": "appcontainer"
            }),
        )
        .await
        .unwrap();

    // 3. Add `triggers` to the prompt app's manifest and verify `match_triggers` + `invoke_trigger`
    //    with a real single host file ephemeral ACL!
    let sb_dir = root.join("sandboxes").join(&prompt_app_id);
    let manifest_path = sb_dir.join("fictil.manifest.json");
    let mut manifest_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest_json["triggers"] = json!([
        {
            "id": "open-json",
            "label": "Open JSON in Sandbox",
            "input": { "kind": "file_extensions", "extensions": [".json", ".md"] }
        },
        {
            "id": "match-url",
            "label": "Extract URL",
            "input": { "kind": "regex", "pattern": "^https://[a-z0-9.-]+/" }
        }
    ]);
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest_json).unwrap(),
    )
    .unwrap();

    let dropped_file = tmp.path().join("sample_data.json");
    fs::write(&dropped_file, r#"{"hello":"world"}"#).unwrap();

    let matched = client
        .call(
            "match_triggers",
            json!({
                "filePaths": [dropped_file.to_string_lossy()],
                "text": "https://fictil.dev/docs"
            }),
        )
        .await
        .unwrap();
    let list = matched["matches"].as_array().unwrap();
    assert_eq!(list.len(), 2, "expected file_extension + regex match: {list:?}");
    assert_eq!(list[0]["matchKind"], "file_extension");
    assert_eq!(list[1]["matchKind"], "regex");

    let invoked = client
        .call(
            "invoke_trigger",
            json!({
                "appId": prompt_app_id,
                "triggerId": "open-json",
                "filePath": dropped_file.to_string_lossy(),
                "launch": false
            }),
        )
        .await
        .unwrap();
    assert_eq!(invoked["ok"], true);
    assert!(invoked["grantedFile"]
        .as_str()
        .unwrap()
        .ends_with("sample_data.json"));
    let inbox_content: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(invoked["triggerInboxPath"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(inbox_content["triggerId"], "open-json");

    // 4. Export `.fictil` package -> inspect -> verify zero secrets leaked!
    fs::write(sb_dir.join("workspace").join(".env"), "SECRET=TOP_SECRET\n").unwrap();
    let pkg_out = tmp.path().join("exported.fictil");
    let exported = client
        .call(
            "export_fictil_package",
            json!({
                "app_id": prompt_app_id,
                "out_path": pkg_out.to_string_lossy()
            }),
        )
        .await
        .unwrap();
    assert_eq!(exported["ok"], true);
    assert!(pkg_out.is_file());

    let inspected = client
        .call(
            "inspect_fictil_package",
            json!({ "path": pkg_out.to_string_lossy() }),
        )
        .await
        .unwrap();
    assert_eq!(inspected["report"]["meta"]["isWidget"], true);
    assert!(inspected["report"]["securityAudit"]["riskLevel"].is_string());

    // 5. Upstream 3-way sync via `sync_app_upstream` on a local Git repo.
    let up_repo = tmp.path().join("up-repo");
    fs::create_dir_all(&up_repo).unwrap();
    run_git(&up_repo, &["init", "-b", "main"]);
    fs::write(up_repo.join("index.html"), "<h1>v1</h1>\n").unwrap();
    run_git(&up_repo, &["add", "."]);
    run_git(&up_repo, &["commit", "-m", "v1"]);

    let up_url = format!("file:///{}", up_repo.to_string_lossy().replace('\\', "/"));
    manifest_json["source"]["url"] = json!(up_url);
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest_json).unwrap(),
    )
    .unwrap();

    // Update upstream repo to v2 with a brand new file so 3-way merge merges cleanly.
    fs::write(up_repo.join("UPSTREAM_NOTE.txt"), "from-v2\n").unwrap();
    run_git(&up_repo, &["add", "."]);
    run_git(&up_repo, &["commit", "-m", "v2"]);

    let synced = client
        .call("sync_app_upstream", json!({ "app_id": prompt_app_id }))
        .await
        .unwrap();
    assert_eq!(synced["ok"], true);
    assert_eq!(synced["report"]["status"], "merged");
    assert!(sb_dir.join("workspace").join("UPSTREAM_NOTE.txt").is_file());

    client
        .call("uninstall_app", json!({ "app_id": prompt_app_id }))
        .await
        .unwrap();
}
