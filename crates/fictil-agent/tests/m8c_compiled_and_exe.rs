use async_trait::async_trait;
use fictil_agent::{
    import_source, scan_workspace, AgentError, ApprovalDecision, ApprovalPrompter, ApprovalRequest,
    CompatibilityVerdict, ImportSource, PolicyDecision, SupportTier, ToolPolicyGate,
};
use fictil_core::{
    AppKind, AppMode, FictilManifest, FictilRoot, IsolationLevel, MirrorConfig, NetworkPolicy,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct DenyAllPrompter;

#[async_trait]
impl ApprovalPrompter for DenyAllPrompter {
    async fn request_approval(&self, _req: ApprovalRequest) -> Result<ApprovalDecision, AgentError> {
        Ok(ApprovalDecision::Deny)
    }
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

#[test]
fn scanner_unlocks_go_rust_cmake_dotnet_and_portable_exe_with_required_toolchains() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Go HTTP service + React frontend hybrid -> Web + [go, node]
    let go_web = tmp.path().join("go-react-app");
    write_file(
        &go_web.join("go.mod"),
        "module example.com/demo\n\ngo 1.24\nrequire github.com/gin-gonic/gin v1.10.0\n",
    );
    write_file(
        &go_web.join("package.json"),
        r#"{"dependencies":{"react":"19.0.0"},"devDependencies":{"vite":"6.0.0"}}"#,
    );
    let go_report = scan_workspace(&go_web).unwrap();
    match go_report.verdict {
        CompatibilityVerdict::Supported {
            tier,
            detected_stack,
            suggested_kind,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier2Compiled);
            assert_eq!(suggested_kind, AppKind::Web);
            assert!(detected_stack.contains(&"go".to_string()));
            assert!(detected_stack.contains(&"react".to_string()));
        }
        other => panic!("expected Tier2Compiled Go+React, got {other:?}"),
    }
    assert!(go_report.required_toolchains.contains(&"go".to_string()));
    assert!(go_report.required_toolchains.contains(&"node".to_string()));

    // 2. Rust Web (axum) -> Tier2Compiled + Web + [rust]
    let rust_web = tmp.path().join("rust-axum");
    write_file(
        &rust_web.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n[dependencies]\naxum = \"0.8\"\n",
    );
    let rust_report = scan_workspace(&rust_web).unwrap();
    match rust_report.verdict {
        CompatibilityVerdict::Supported {
            tier,
            suggested_kind,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier2Compiled);
            assert_eq!(suggested_kind, AppKind::Web);
        }
        other => panic!("expected Tier2Compiled Rust Web, got {other:?}"),
    }
    assert_eq!(rust_report.required_toolchains, vec!["rust".to_string()]);

    // 3. CMake C++ GUI (SDL2) -> Tier2Compiled + NativeGui + [cmake, llvm-mingw, ninja]
    let cmake_gui = tmp.path().join("cmake-sdl");
    write_file(
        &cmake_gui.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.25)\nproject(Demo)\nfind_package(SDL2 REQUIRED)\n",
    );
    let cmake_report = scan_workspace(&cmake_gui).unwrap();
    match cmake_report.verdict {
        CompatibilityVerdict::Supported {
            tier,
            suggested_kind,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier2Compiled);
            assert_eq!(suggested_kind, AppKind::NativeGui);
        }
        other => panic!("expected Tier2Compiled CMake GUI, got {other:?}"),
    }
    assert_eq!(
        cmake_report.required_toolchains,
        vec![
            "cmake".to_string(),
            "llvm-mingw".to_string(),
            "ninja".to_string()
        ]
    );

    // 4. .NET Web SDK -> Tier2Compiled + Web + [dotnet]
    let dotnet_web = tmp.path().join("dotnet-web");
    write_file(
        &dotnet_web.join("App.csproj"),
        "<Project Sdk=\"Microsoft.NET.Sdk.Web\"><PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>",
    );
    let dotnet_report = scan_workspace(&dotnet_web).unwrap();
    match dotnet_report.verdict {
        CompatibilityVerdict::Supported {
            tier,
            suggested_kind,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier2Compiled);
            assert_eq!(suggested_kind, AppKind::Web);
        }
        other => panic!("expected Tier2Compiled .NET Web, got {other:?}"),
    }
    assert_eq!(dotnet_report.required_toolchains, vec!["dotnet".to_string()]);

    // 5. Portable `.exe` workspace (real cmd.exe) -> Tier2PortableExe + Cli
    let exe_ws = tmp.path().join("exe-ws");
    fs::create_dir_all(&exe_ws).unwrap();
    let cmd_exe = Path::new(r"C:\Windows\System32\cmd.exe");
    fs::copy(cmd_exe, exe_ws.join("my-cli.exe")).unwrap();
    let exe_report = scan_workspace(&exe_ws).unwrap();
    match exe_report.verdict {
        CompatibilityVerdict::Supported {
            tier,
            detected_stack,
            suggested_kind,
            ..
        } => {
            assert_eq!(tier, SupportTier::Tier2PortableExe);
            assert_eq!(suggested_kind, AppKind::Cli);
            assert!(detected_stack.contains(&"portable-exe".to_string()));
            assert!(detected_stack.contains(&"pe-console".to_string()));
        }
        other => panic!("expected Tier2PortableExe, got {other:?}"),
    }
}

#[tokio::test]
async fn import_portable_exe_supports_gui_direct_cli_web_shell_and_blocks_admin_exe() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("FictilRoot")).unwrap();
    root.ensure_layout().unwrap();

    // 1. Direct GUI `.exe` import (real Windows notepad.exe).
    let notepad = Path::new(r"C:\Windows\System32\notepad.exe");
    if notepad.is_file() {
        let imported = import_source(
            &root,
            &ImportSource::PortableExe {
                path: notepad.to_path_buf(),
                wrap_cli_with_web_shell: false,
            },
            Some("Portable Notepad"),
            Path::new(""),
            &MirrorConfig::default(),
        )
        .await
        .expect("import notepad.exe");

        assert_eq!(imported.source_meta.source_type, "portable_exe");
        assert!(imported.workspace_dir.join("notepad.exe").is_file());
        assert!(imported.sandbox_dir.join(".fictil").join("icon.ico").is_file());

        let manifest = FictilManifest::load(&imported.sandbox_dir.join("fictil.manifest.json"))
            .expect("load generated manifest");
        assert_eq!(manifest.app_mode, AppMode::PrebuiltExe);
        assert_eq!(manifest.kind, AppKind::NativeGui);
        assert_eq!(manifest.start.cmd, "./notepad.exe");
        let perms = manifest.declared_permissions.expect("default permissions");
        assert_eq!(perms.isolation_level, IsolationLevel::AppContainer);
        assert_eq!(perms.network_policy, NetworkPolicy::Offline);
        assert_eq!(manifest.shutdown.unwrap().graceful_close_timeout_sec, 5);
    }

    // 2. Console CLI `.exe` with malleable Web GUI shell (`shell: false`, zero shell interpolation).
    let cmd_exe = Path::new(r"C:\Windows\System32\cmd.exe");
    let imported_cli = import_source(
        &root,
        &ImportSource::PortableExe {
            path: cmd_exe.to_path_buf(),
            wrap_cli_with_web_shell: true,
        },
        Some("CLI Wrapper Demo"),
        Path::new(""),
        &MirrorConfig::default(),
    )
    .await
    .expect("import cmd.exe with Web shell");

    assert!(imported_cli.workspace_dir.join("cmd.exe").is_file());
    let server_js = fs::read_to_string(imported_cli.workspace_dir.join("shell/server.mjs")).unwrap();
    let index_html =
        fs::read_to_string(imported_cli.workspace_dir.join("shell/index.html")).unwrap();
    assert!(server_js.contains("shell: false"));
    assert!(server_js.contains("127.0.0.1"));
    assert!(!server_js.contains("cmd /c"));
    assert!(index_html.contains("CLI Wrapper Demo"));

    let cli_manifest = FictilManifest::load(&imported_cli.sandbox_dir.join("fictil.manifest.json"))
        .expect("load CLI Web shell manifest");
    assert_eq!(cli_manifest.kind, AppKind::Web);
    assert_eq!(cli_manifest.runtimes.node.as_deref(), Some("22"));
    assert_eq!(cli_manifest.start.cmd, "node");
    assert_eq!(cli_manifest.start.args, vec!["shell/server.mjs".to_string()]);

    // 3. Reject synthetic PE with `requireAdministrator`.
    let admin_exe = tmp.path().join("uac_installer.exe");
    let mut bytes = vec![0u8; 512];
    bytes[0..2].copy_from_slice(b"MZ");
    bytes[60..64].copy_from_slice(&128u32.to_le_bytes());
    bytes[128..132].copy_from_slice(b"PE\0\0");
    bytes[128 + 20..128 + 22].copy_from_slice(&240u16.to_le_bytes());
    let opt = 128 + 24;
    bytes[opt..opt + 2].copy_from_slice(&0x020bu16.to_le_bytes());
    bytes[opt + 68..opt + 70].copy_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(br#"<requestedExecutionLevel level="requireAdministrator"/>"#);
    fs::write(&admin_exe, &bytes).unwrap();

    let err = import_source(
        &root,
        &ImportSource::PortableExe {
            path: admin_exe,
            wrap_cli_with_web_shell: false,
        },
        None,
        Path::new(""),
        &MirrorConfig::default(),
    )
    .await
    .expect_err("requireAdministrator exe must be rejected");
    assert!(matches!(err, AgentError::PolicyDenied(_)), "got {err:?}");
}

#[test]
fn policy_gate_allows_safe_compiled_build_tools_and_blocks_escapes_or_exec() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox_dir = tmp.path().join("sb");
    fs::create_dir_all(sandbox_dir.join("workspace")).unwrap();
    let gate = ToolPolicyGate::new(sandbox_dir, "demo-app".into(), Arc::new(DenyAllPrompter));

    for (cmd, args) in [
        ("go", vec!["build", "-o", "bin/app.exe", "."]),
        ("go", vec!["mod", "download"]),
        ("cargo", vec!["build", "--release"]),
        ("cargo", vec!["fetch"]),
        ("cmake", vec!["-S", ".", "-B", "build", "-G", "Ninja"]),
        ("cmake", vec!["--build", "build"]),
        ("ninja", vec!["-C", "build"]),
        ("dotnet", vec!["build", "-c", "Release"]),
        ("sccache", vec!["--show-stats"]),
    ] {
        let owned: Vec<String> = args.into_iter().map(str::to_string).collect();
        assert_eq!(
            gate.classify_command(cmd, &owned),
            PolicyDecision::Allow,
            "expected Green allow for {cmd} {owned:?}"
        );
    }

    // Arbitrary code execution / script execution / path escape / metacharacters stay gated!
    for (cmd, args) in [
        ("go", vec!["run", "."]),
        ("cargo", vec!["run"]),
        ("dotnet", vec!["run"]),
        ("cmake", vec!["-P", "evil.cmake"]),
        ("cmake", vec!["-E", "remove_directory", "."]),
        ("cargo", vec!["build", "--manifest-path", r"..\outside\Cargo.toml"]),
        ("go", vec!["build", ".; whoami"]),
    ] {
        let owned: Vec<String> = args.into_iter().map(str::to_string).collect();
        assert!(
            !matches!(gate.classify_command(cmd, &owned), PolicyDecision::Allow),
            "expected non-Green for {cmd} {owned:?}"
        );
    }

    // Suppress unused import warning on PathBuf.
    let _ = PathBuf::new();
}
