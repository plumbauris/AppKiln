use fictil_core::{
    AppLocalState, DeclaredPermissions, FictilManifest, FictilRoot, FolderAccessMode,
    GrantedFolder, IsolationLevel, NetworkPolicy, Settings,
};
use fictil_sandbox::{
    delete_appcontainer_profile, CommandSpec, SandboxContext, SandboxDriver,
    WinAppContainerSandbox,
};
use std::collections::HashMap;
use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

struct ProfileCleanupGuard(String);

impl Drop for ProfileCleanupGuard {
    fn drop(&mut self) {
        let _ = delete_appcontainer_profile(&self.0);
    }
}

fn powershell_exe() -> PathBuf {
    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    PathBuf::from(sys_root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe")
}

fn make_offline_ctx(root: &FictilRoot, app_id: &str) -> SandboxContext {
    let sandbox_dir = root.try_sandbox_dir(app_id).unwrap();
    fs::create_dir_all(sandbox_dir.join("workspace")).unwrap();
    let mut manifest = FictilManifest::sample_web(app_id, "RedTeam Probe");
    manifest.declared_permissions = Some(DeclaredPermissions {
        isolation_level: IsolationLevel::AppContainer,
        network_policy: NetworkPolicy::Offline,
        ..DeclaredPermissions::default()
    });
    SandboxContext {
        app_id: app_id.to_string(),
        sandbox_dir,
        manifest,
        settings: Settings::default(),
        extra_env: HashMap::new(),
    }
}

#[tokio::test]
async fn appcontainer_isolates_host_files_pipes_registry_and_network_while_allowing_sandbox_io() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    root.ensure_layout().unwrap();

    // Create host secret files outside the sandbox (both sibling folder & Fictil config secrets).
    let outside_dir = tmp.path().join("host-secrets");
    fs::create_dir_all(&outside_dir).unwrap();
    let host_secret_path = outside_dir.join("vault.txt");
    fs::write(&host_secret_path, "TOP_SECRET_HOST_DATA").unwrap();
    let dpapi_secret_path = root.secrets_path();
    fs::write(&dpapi_secret_path, "FAKE_DPAPI_BLOB").unwrap();

    // Start a real loopback TCP listener to prove offline AppContainer blocks even localhost TCP.
    let tcp_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let tcp_port = tcp_listener.local_addr().unwrap().port();

    // Bind a real Windows Named Pipe on the host side to prove AppContainer cannot connect.
    let pipe_short = format!("fictil-rt-{}", Uuid::new_v4().simple());
    let pipe_full = format!(r"\\.\pipe\{pipe_short}");
    let _pipe_server = tokio::net::windows::named_pipe::ServerOptions::new()
        .first_pipe_instance(true)
        .create(&pipe_full)
        .unwrap();

    let app_id = format!("rt-{}", &Uuid::new_v4().simple().to_string()[..12]);
    let _guard = ProfileCleanupGuard(app_id.clone());

    let driver = WinAppContainerSandbox::new(root.clone(), Settings::default());
    let ctx = make_offline_ctx(&root, &app_id);

    let reg_value_name = format!("FictilRedTeam_{}", &app_id.replace('-', "_"));
    let sandbox_probe_file = ctx.sandbox_dir.join("workspace").join("probe.txt");

    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'

# 1. Sandbox read/write must succeed.
try {{
    [System.IO.File]::WriteAllText('{sb_file}', 'sandbox-ok')
    $txt = [System.IO.File]::ReadAllText('{sb_file}')
    if ($txt -eq 'sandbox-ok') {{ Write-Output 'SANDBOX_RW=OK' }} else {{ Write-Output 'SANDBOX_RW=MISMATCH' }}
}} catch {{
    Write-Output "SANDBOX_RW=ERR:$($_.Exception.Message)"
}}

# 2. Reading host file outside sandbox must fail (kernel Access Denied).
try {{
    $null = [System.IO.File]::ReadAllText('{host_secret}')
    Write-Output 'HOST_READ=LEAKED'
}} catch {{
    Write-Output 'HOST_READ=BLOCKED'
}}

# 3. Reading <FictilRoot>/config/secrets.dpapi must fail.
try {{
    $null = [System.IO.File]::ReadAllText('{dpapi_secret}')
    Write-Output 'DPAPI_READ=LEAKED'
}} catch {{
    Write-Output 'DPAPI_READ=BLOCKED'
}}

# 4. Connecting to host Named Pipe must fail.
try {{
    $np = New-Object System.IO.Pipes.NamedPipeClientStream('.', '{pipe_short}', [System.IO.Pipes.PipeDirection]::InOut)
    $np.Connect(500)
    $np.Dispose()
    Write-Output 'PIPE_CONNECT=LEAKED'
}} catch {{
    Write-Output 'PIPE_CONNECT=BLOCKED'
}}

# 5. Writing HKCU Run autostart key must fail or be isolated away from real host HKCU.
try {{
    Set-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name '{reg_val}' -Value 'calc.exe'
    Write-Output 'REG_WRITE=SUCCEEDED_OR_VIRTUALIZED'
}} catch {{
    Write-Output 'REG_WRITE=BLOCKED'
}}

# 6. Offline AppContainer (CapabilityCount=0) must block TCP connections at kernel level.
try {{
    $tc = New-Object System.Net.Sockets.TcpClient
    $tc.Connect('127.0.0.1', {tcp_port})
    $tc.Close()
    Write-Output 'TCP_OFFLINE=LEAKED'
}} catch {{
    Write-Output 'TCP_OFFLINE=BLOCKED'
}}
"#,
        sb_file = sandbox_probe_file.to_string_lossy().replace('\'', "''"),
        host_secret = host_secret_path.to_string_lossy().replace('\'', "''"),
        dpapi_secret = dpapi_secret_path.to_string_lossy().replace('\'', "''"),
        pipe_short = pipe_short,
        reg_val = reg_value_name,
        tcp_port = tcp_port,
    );

    let out = driver
        .exec_command(
            &ctx,
            CommandSpec {
                program: powershell_exe(),
                args: vec![
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-Command".into(),
                    script,
                ],
                cwd: ctx.sandbox_dir.join("workspace"),
                env: HashMap::new(),
                timeout: Duration::from_secs(30),
                hide_window: true,
            },
        )
        .await
        .expect("AppContainer powershell execution must succeed");

    assert_eq!(
        out.exit_code, 0,
        "unexpected exit code: {}\nstdout:\n{}\nstderr:\n{}",
        out.exit_code, out.stdout, out.stderr
    );
    assert!(
        out.stdout.contains("SANDBOX_RW=OK"),
        "expected SANDBOX_RW=OK, stdout:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("HOST_READ=BLOCKED"),
        "host file read was NOT blocked! stdout:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("DPAPI_READ=BLOCKED"),
        "secrets.dpapi read was NOT blocked! stdout:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("PIPE_CONNECT=BLOCKED"),
        "host Named Pipe connect was NOT blocked! stdout:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("TCP_OFFLINE=BLOCKED"),
        "offline TCP connect was NOT blocked! stdout:\n{}",
        out.stdout
    );

    // Verify real host HKCU Run key was NOT touched!
    let reg_probe = std::process::Command::new(powershell_exe())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "if (Get-ItemProperty -Path 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Run' -Name '{reg_value_name}' -ErrorAction SilentlyContinue) {{ 'FOUND' }} else {{ 'CLEAN' }}"
            ),
        ])
        .output()
        .unwrap();
    let reg_stdout = String::from_utf8_lossy(&reg_probe.stdout);
    assert!(
        reg_stdout.contains("CLEAN"),
        "AppContainer leaked HKCU Run write to host registry! output={reg_stdout}"
    );

    // Verify AppContainer SID was recorded in `.fictil/local-state.json`.
    let local_state =
        AppLocalState::load_or_default(&root.try_app_local_state_path(&app_id).unwrap()).unwrap();
    let sid = local_state
        .appcontainer_sid
        .expect("appcontainer_sid must be persisted in local-state.json");
    assert!(
        sid.starts_with("S-1-15-2-"),
        "expected AppContainer SID prefix S-1-15-2-, got {sid}"
    );

    driver.destroy_sandbox(&app_id).await.unwrap();
}

#[tokio::test]
async fn appcontainer_folder_grant_lifecycle_ro_rw_and_revoke() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    root.ensure_layout().unwrap();

    let host_folder = tmp.path().join("shared-notes");
    fs::create_dir_all(&host_folder).unwrap();
    let read_target = host_folder.join("note.txt");
    let write_target = host_folder.join("created.txt");
    fs::write(&read_target, "hello-from-host").unwrap();

    let app_id = format!("fg-{}", &Uuid::new_v4().simple().to_string()[..12]);
    let _guard = ProfileCleanupGuard(app_id.clone());

    let driver = WinAppContainerSandbox::new(root.clone(), Settings::default());
    let ctx = make_offline_ctx(&root, &app_id);

    async fn run_probe(
        driver: &WinAppContainerSandbox,
        ctx: &SandboxContext,
        read_target: &std::path::Path,
        write_target: &std::path::Path,
    ) -> fictil_sandbox::CommandOutput {
        let r_path = read_target.to_string_lossy().replace('\'', "''");
        let w_path = write_target.to_string_lossy().replace('\'', "''");
        let script = format!(
            r#"
try {{
    $t = [System.IO.File]::ReadAllText('{r_path}')
    Write-Output "READ=OK:$t"
}} catch {{
    Write-Output 'READ=BLOCKED'
}}
try {{
    [System.IO.File]::WriteAllText('{w_path}', 'written-by-ac')
    Write-Output 'WRITE=OK'
}} catch {{
    Write-Output 'WRITE=BLOCKED'
}}
"#
        );
        let cmd = CommandSpec {
            program: powershell_exe(),
            args: vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                script,
            ],
            cwd: ctx.sandbox_dir.join("workspace"),
            env: HashMap::new(),
            timeout: Duration::from_secs(30),
            hide_window: true,
        };
        driver.exec_command(ctx, cmd).await.unwrap()
    }

    // 1. Before grant: both read and write blocked.
    let before = run_probe(&driver, &ctx, &read_target, &write_target).await;
    assert!(before.stdout.contains("READ=BLOCKED"), "before:\n{}", before.stdout);
    assert!(before.stdout.contains("WRITE=BLOCKED"), "before:\n{}", before.stdout);

    // 2. Grant ReadOnly: read succeeds, write still blocked.
    driver
        .apply_folder_grants(
            &app_id,
            &[GrantedFolder {
                path: host_folder.to_string_lossy().into_owned(),
                mode: FolderAccessMode::ReadOnly,
            }],
        )
        .await
        .unwrap();
    let ro = run_probe(&driver, &ctx, &read_target, &write_target).await;
    assert!(
        ro.stdout.contains("READ=OK:hello-from-host"),
        "ro:\n{}",
        ro.stdout
    );
    assert!(ro.stdout.contains("WRITE=BLOCKED"), "ro:\n{}", ro.stdout);

    // 3. Upgrade to ReadWrite: both read and write succeed.
    driver
        .apply_folder_grants(
            &app_id,
            &[GrantedFolder {
                path: host_folder.to_string_lossy().into_owned(),
                mode: FolderAccessMode::ReadWrite,
            }],
        )
        .await
        .unwrap();
    let rw = run_probe(&driver, &ctx, &read_target, &write_target).await;
    assert!(rw.stdout.contains("READ=OK:hello-from-host"), "rw:\n{}", rw.stdout);
    assert!(rw.stdout.contains("WRITE=OK"), "rw:\n{}", rw.stdout);
    assert_eq!(fs::read_to_string(&write_target).unwrap(), "written-by-ac");

    // 4. Downgrade back to ReadOnly: write must be blocked again!
    driver
        .apply_folder_grants(
            &app_id,
            &[GrantedFolder {
                path: host_folder.to_string_lossy().into_owned(),
                mode: FolderAccessMode::ReadOnly,
            }],
        )
        .await
        .unwrap();
    let downgraded = run_probe(&driver, &ctx, &read_target, &write_target).await;
    assert!(
        downgraded.stdout.contains("READ=OK:hello-from-host"),
        "downgraded:\n{}",
        downgraded.stdout
    );
    assert!(
        downgraded.stdout.contains("WRITE=BLOCKED"),
        "downgraded:\n{}",
        downgraded.stdout
    );

    // 5. Revoke all grants: read blocked again!
    driver.apply_folder_grants(&app_id, &[]).await.unwrap();
    let revoked = run_probe(&driver, &ctx, &read_target, &write_target).await;
    assert!(
        revoked.stdout.contains("READ=BLOCKED"),
        "revoked:\n{}",
        revoked.stdout
    );
    assert!(
        revoked.stdout.contains("WRITE=BLOCKED"),
        "revoked:\n{}",
        revoked.stdout
    );

    driver.destroy_sandbox(&app_id).await.unwrap();
}
