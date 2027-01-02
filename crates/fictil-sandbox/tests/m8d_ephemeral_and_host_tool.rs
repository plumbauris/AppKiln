use fictil_core::{
    DeclaredPermissions, FictilManifest, FictilRoot, FolderAccessMode, IsolationLevel,
    NetworkPolicy, Settings,
};
use fictil_sandbox::{
    validate_grantable_host_file, CommandSpec, HostToolSandbox, SandboxContext, SandboxDriver,
    WinAppContainerSandbox,
};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

#[test]
fn validate_grantable_host_file_allows_user_data_and_blocks_secrets_and_system_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("FictilRoot")).unwrap();
    root.ensure_layout().unwrap();

    let good_file = tmp.path().join("sample.sqlite");
    fs::write(&good_file, b"SQLite format 3\0").unwrap();
    let validated = validate_grantable_host_file(&root, &good_file.to_string_lossy()).unwrap();
    assert!(validated.is_file());

    let env_file = tmp.path().join(".env");
    fs::write(&env_file, "SECRET=123").unwrap();
    assert!(validate_grantable_host_file(&root, &env_file.to_string_lossy()).is_err());

    let dpapi_file = tmp.path().join("secrets.dpapi");
    fs::write(&dpapi_file, b"cipher").unwrap();
    assert!(validate_grantable_host_file(&root, &dpapi_file.to_string_lossy()).is_err());

    let pem_file = tmp.path().join("private.pem");
    fs::write(&pem_file, b"KEY").unwrap();
    assert!(validate_grantable_host_file(&root, &pem_file.to_string_lossy()).is_err());

    assert!(validate_grantable_host_file(&root, r"C:\Windows\System32\cmd.exe").is_err());
    assert!(validate_grantable_host_file(&root, r"\\server\share\file.txt").is_err());
}

#[tokio::test]
async fn appcontainer_ephemeral_single_file_acl_isolates_siblings_and_revokes_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("FictilEphemeral")).unwrap();
    root.ensure_layout().unwrap();

    let app_id = format!("m8d-eph-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let sandbox_dir = root.try_sandbox_dir(&app_id).unwrap();
    fs::create_dir_all(sandbox_dir.join("workspace")).unwrap();

    // Two sibling files in the same host directory: ONLY `allowed.txt` receives an ephemeral ACE.
    let host_dir = tmp.path().join("HostBundle");
    fs::create_dir_all(&host_dir).unwrap();
    let allowed_file = host_dir.join("allowed.txt");
    let sibling_secret = host_dir.join("sibling_secret.txt");
    fs::write(&allowed_file, "EPHEMERAL_FILE_OK").unwrap();
    fs::write(&sibling_secret, "TOP_SECRET_SIBLING").unwrap();

    let driver = WinAppContainerSandbox::new(root.clone(), Settings::default());
    let mut manifest = FictilManifest::sample_web(&app_id, "Ephemeral Test");
    manifest.declared_permissions = Some(DeclaredPermissions {
        isolation_level: IsolationLevel::AppContainer,
        network_policy: NetworkPolicy::Offline,
        ..Default::default()
    });
    let ctx = SandboxContext {
        app_id: app_id.clone(),
        sandbox_dir: sandbox_dir.clone(),
        manifest,
        settings: Settings::default(),
        extra_env: HashMap::new(),
    };

    driver.prepare_sandbox(&ctx).await.unwrap();
    let granted = driver
        .grant_ephemeral_file(&app_id, &allowed_file, FolderAccessMode::ReadOnly)
        .await
        .expect("grant single file ACL");
    assert_eq!(
        granted.file_name().and_then(|n| n.to_str()),
        Some("allowed.txt")
    );

    // Open the target file directly via `[System.IO.File]::ReadAllText` (`CreateFileW` on exact
    // file path without listing the parent folder), verifying AppContainer can read ONLY
    // `allowed.txt` and never its sibling in the same folder.
    let probe = |target: &std::path::Path| {
        let script = format!(
            "[System.IO.File]::ReadAllText('{}')",
            target.to_string_lossy().replace('\'', "''")
        );
        let cmd = CommandSpec {
            program: PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
            args: vec!["-NoProfile".into(), "-Command".into(), script],
            cwd: sandbox_dir.join("workspace"),
            env: HashMap::new(),
            timeout: Duration::from_secs(15),
            hide_window: true,
        };
        driver.exec_command(&ctx, cmd)
    };

    // 1. Granted single file IS readable inside AppContainer.
    let ok_out = probe(&allowed_file).await.unwrap();
    assert_eq!(ok_out.exit_code, 0, "stderr: {}", ok_out.stderr);
    assert!(ok_out.stdout.contains("EPHEMERAL_FILE_OK"));

    // 2. Sibling file in the EXACT SAME directory is kernel-denied!
    let deny_sibling = probe(&sibling_secret).await.unwrap();
    assert_ne!(
        deny_sibling.exit_code, 0,
        "AppContainer must NOT read ungranted sibling file! stdout={}",
        deny_sibling.stdout
    );

    // 3. After revoke_ephemeral_files, `allowed.txt` is kernel-denied again!
    driver.revoke_ephemeral_files(&app_id).await.unwrap();
    let after_revoke = probe(&allowed_file).await.unwrap();
    assert_ne!(
        after_revoke.exit_code, 0,
        "AppContainer must NOT read file after ephemeral revoke! stdout={}",
        after_revoke.stdout
    );

    driver.destroy_sandbox(&app_id).await.unwrap();
}

#[tokio::test]
async fn host_tool_sandbox_preserves_host_env_and_blocks_admin_exec_command() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("FictilHostTool")).unwrap();
    root.ensure_layout().unwrap();

    let driver = HostToolSandbox::new(root.clone(), Settings::default());
    let sandbox_dir = root.try_sandbox_dir("cleaner-app").unwrap();
    fs::create_dir_all(sandbox_dir.join("workspace")).unwrap();

    let mut manifest = FictilManifest::sample_web("cleaner-app", "Cleaner");
    manifest.declared_permissions = Some(DeclaredPermissions {
        isolation_level: IsolationLevel::HostUser,
        network_policy: NetworkPolicy::Offline,
        ..Default::default()
    });
    let ctx = SandboxContext {
        app_id: "cleaner-app".into(),
        sandbox_dir: sandbox_dir.clone(),
        manifest: manifest.clone(),
        settings: Settings::default(),
        extra_env: HashMap::new(),
    };

    let out = driver
        .exec_command(
            &ctx,
            CommandSpec {
                program: PathBuf::from(r"C:\Windows\System32\cmd.exe"),
                args: vec!["/C".into(), "echo %USERPROFILE%".into()],
                cwd: sandbox_dir.join("workspace"),
                env: HashMap::new(),
                timeout: Duration::from_secs(10),
                hide_window: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(out.exit_code, 0);
    if let Ok(real_up) = std::env::var("USERPROFILE") {
        assert!(
            out.stdout.to_ascii_lowercase().contains(&real_up.to_ascii_lowercase()),
            "host_user should preserve real USERPROFILE ({real_up}), got: {}",
            out.stdout
        );
    }

    // HostAdmin refuses automated background `exec_command`.
    let mut admin_manifest = manifest;
    admin_manifest.declared_permissions = Some(DeclaredPermissions {
        isolation_level: IsolationLevel::HostAdmin,
        network_policy: NetworkPolicy::Offline,
        ..Default::default()
    });
    let admin_ctx = SandboxContext {
        manifest: admin_manifest,
        ..ctx
    };
    let err = driver
        .exec_command(
            &admin_ctx,
            CommandSpec {
                program: PathBuf::from(r"C:\Windows\System32\cmd.exe"),
                args: vec!["/C".into(), "whoami".into()],
                cwd: sandbox_dir.join("workspace"),
                env: HashMap::new(),
                timeout: Duration::from_secs(10),
                hide_window: true,
            },
        )
        .await
        .expect_err("host_admin exec_command must be rejected");
    assert!(err.to_string().contains("host_admin"));
}
