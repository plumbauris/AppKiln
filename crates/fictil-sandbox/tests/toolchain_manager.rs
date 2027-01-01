use axum::{routing::get, Router};
use fictil_core::{FictilRoot, MirrorConfig, MirrorPreset, Settings};
use fictil_sandbox::{
    resolve_internal_toolchain_program, EnvBuilder, MsvcEnvManifest, TargetTriple,
    ToolchainCatalog, ToolchainCategory, ToolchainDescriptor, ToolchainId, ToolchainInstallerKind,
    ToolchainManager,
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use tokio::net::TcpListener;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn build_zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default();
        for (name, body) in entries {
            writer.start_file(*name, opts).unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap();
    }
    cursor.into_inner()
}

#[test]
fn default_windows_catalog_contains_all_three_waves_and_msvc_license_gate() {
    let catalog = ToolchainCatalog::default_windows_x64();
    for id in [
        "uv",
        "node",
        "pnpm",
        "git",
        "go",
        "cmake",
        "ninja",
        "llvm-mingw",
        "msvc",
        "rust",
        "sccache",
        "dotnet",
    ] {
        assert!(
            catalog.get(id).is_some(),
            "missing toolchain '{id}' in default catalog"
        );
    }

    let msvc = catalog.get("msvc").unwrap();
    assert!(msvc.requires_license_acceptance);
    assert!(msvc.license_url.is_some());
    assert!(msvc.license_summary_zh.is_some());
    assert!(msvc.license_summary_en.is_some());

    // Alias lookup works cleanly.
    assert_eq!(catalog.get("golang").unwrap().id.as_str(), "go");
    assert_eq!(catalog.get("cargo").unwrap().id.as_str(), "rust");
    assert_eq!(catalog.get("mingw").unwrap().id.as_str(), "llvm-mingw");
}

#[tokio::test]
async fn toolchain_manager_installs_verifies_measures_and_uninstalls_with_license_gate() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    root.ensure_layout().unwrap();

    // Serve a fake portable Go zip + a license-gated MSVC dummy endpoint over localhost.
    let go_zip = build_zip_bytes(&[("go/bin/go.exe", b"MZ-FAKE-GO-BINARY")]);
    let go_sha = format!("{:x}", Sha256::digest(&go_zip));

    let go_zip_clone = go_zip.clone();
    let app = Router::new().route(
        "/go.zip",
        get(move || {
            let body = go_zip_clone.clone();
            async move { body }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let catalog = ToolchainCatalog::new(
        TargetTriple::WindowsX64,
        vec![
            ToolchainDescriptor {
                id: ToolchainId::new("go").unwrap(),
                display_name: "Go".into(),
                category: ToolchainCategory::Go,
                version: "1.24.2".into(),
                target: TargetTriple::WindowsX64,
                installer: ToolchainInstallerKind::ZipArchive,
                urls_global: vec![format!("http://{addr}/go.zip")],
                urls_china: vec![],
                sha256: Some(go_sha),
                binary_rel_path: "bin/go.exe".into(),
                cache_dir_name: Some("go".into()),
                requires_license_acceptance: false,
                license_url: None,
                license_summary_zh: None,
                license_summary_en: None,
            },
            ToolchainDescriptor {
                id: ToolchainId::new("msvc").unwrap(),
                display_name: "MSVC".into(),
                category: ToolchainCategory::NativeBuild,
                version: "vs17".into(),
                target: TargetTriple::WindowsX64,
                installer: ToolchainInstallerKind::VsManifestUnpack,
                urls_global: vec![format!("http://{addr}/channel")],
                urls_china: vec![],
                sha256: None,
                binary_rel_path: "vc/bin/Hostx64/x64/cl.exe".into(),
                cache_dir_name: None,
                requires_license_acceptance: true,
                license_url: Some("https://example.invalid/license".into()),
                license_summary_zh: Some("zh".into()),
                license_summary_en: Some("en".into()),
            },
        ],
    );

    let mgr = ToolchainManager::new(root.clone(), catalog);

    // 1. License-gated MSVC MUST reject when license_accepted == false.
    let err = mgr
        .ensure_toolchain(
            "msvc",
            MirrorPreset::Global,
            &MirrorConfig::default(),
            false,
            false,
            None,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("license"));

    // 2. Install Go from mock server -> flattens `go/` top-level dir & writes `.version`.
    let go_bin = mgr
        .ensure_toolchain(
            "go",
            MirrorPreset::Global,
            &MirrorConfig::default(),
            false,
            false,
            None,
        )
        .await
        .unwrap();
    assert!(go_bin.is_file());
    assert_eq!(mgr.resolve_installed("go"), Some(go_bin.clone()));
    assert_eq!(
        resolve_internal_toolchain_program(&root, "go"),
        Some(go_bin.clone())
    );

    // Seed fake Go cache bytes in `<FictilRoot>/store/go`.
    let go_cache = root.store_dir().join("go").join("pkg");
    fs::create_dir_all(&go_cache).unwrap();
    fs::write(go_cache.join("mod.dat"), vec![b'x'; 2048]).unwrap();

    let statuses = mgr.status_all();
    let go_status = statuses.iter().find(|s| s.id == "go").unwrap();
    assert!(go_status.installed);
    assert!(go_status.disk_bytes >= 17);
    assert_eq!(go_status.cache_bytes, 2048);

    // 3. Uninstall with `clear_cache: true` removes both runtime and cache cleanly.
    let reclaimed = mgr.uninstall_toolchain("go", true).await.unwrap();
    assert!(reclaimed >= 2048);
    assert!(mgr.resolve_installed("go").is_none());
    assert!(!root.runtimes_dir().join("go").exists());
    assert!(!root.store_dir().join("go").exists());

    server.abort();
}

#[test]
fn env_builder_isolates_go_rust_cmake_msvc_sccache_and_dotnet_under_fictil_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    root.ensure_layout().unwrap();
    let sandbox_dir = root.try_sandbox_dir("compile-app").unwrap();
    fs::create_dir_all(&sandbox_dir).unwrap();

    // Simulate installed sccache + portable MSVC env.json.
    fs::create_dir_all(root.runtimes_dir().join("sccache")).unwrap();
    fs::write(
        root.runtimes_dir().join("sccache").join("sccache.exe"),
        b"MZ",
    )
    .unwrap();
    let msvc_dir = root.runtimes_dir().join("msvc");
    fs::create_dir_all(&msvc_dir).unwrap();
    let msvc_manifest = MsvcEnvManifest {
        vc_install_dir: msvc_dir.join("vc").to_string_lossy().into_owned(),
        windows_sdk_dir: msvc_dir.join("sdk").to_string_lossy().into_owned(),
        bin_dirs: vec![msvc_dir.join("vc").join("bin").to_string_lossy().into_owned()],
        include_dirs: vec![msvc_dir.join("vc").join("include").to_string_lossy().into_owned()],
        lib_dirs: vec![msvc_dir.join("vc").join("lib").to_string_lossy().into_owned()],
    };
    fs::write(
        msvc_dir.join("env.json"),
        serde_json::to_vec_pretty(&msvc_manifest).unwrap(),
    )
    .unwrap();

    let mut settings = Settings::default();
    settings.mirror_preset = MirrorPreset::China;
    let env = EnvBuilder::build(&root, &sandbox_dir, &settings, &HashMap::new());

    let root_str = root.root().to_string_lossy().to_string();
    for key in [
        "GOROOT",
        "GOPATH",
        "GOMODCACHE",
        "GOCACHE",
        "RUSTUP_HOME",
        "CARGO_HOME",
        "CARGO_TARGET_DIR",
        "RUSTC_WRAPPER",
        "SCCACHE_DIR",
        "DOTNET_ROOT",
        "DOTNET_CLI_HOME",
        "NUGET_PACKAGES",
        "VCINSTALLDIR",
        "WindowsSdkDir",
        "INCLUDE",
        "LIB",
    ] {
        let val = env.get(key).unwrap_or_else(|| panic!("missing env {key}"));
        assert!(
            val.starts_with(&root_str),
            "{key}={val} escaped FictilRoot {root_str}"
        );
    }

    assert_eq!(env.get("GOTOOLCHAIN").map(String::as_str), Some("local"));
    assert_eq!(env.get("CMAKE_GENERATOR").map(String::as_str), Some("Ninja"));
    assert_eq!(
        env.get("GOPROXY").map(String::as_str),
        Some("https://goproxy.cn,direct")
    );
    assert_eq!(
        env.get("RUSTUP_DIST_SERVER").map(String::as_str),
        Some("https://rsproxy.cn")
    );
    assert_eq!(
        env.get("DOTNET_CLI_TELEMETRY_OPTOUT").map(String::as_str),
        Some("1")
    );
    assert!(env["PATH"].contains(&root.runtimes_dir().join("go").join("bin").to_string_lossy().to_string()));
    assert!(env["PATH"].contains(&root.runtimes_dir().join("rust").join("bin").to_string_lossy().to_string()));
}
