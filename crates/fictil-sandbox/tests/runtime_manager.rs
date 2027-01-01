use axum::{http::StatusCode, routing::get, Router};
use fictil_core::{FictilManifest, FictilRoot, MirrorConfig, MirrorPreset, RuntimeSpec, Settings};
use fictil_sandbox::{
    is_pid_alive, verify_same_volume_hardlink, ArchiveType, CommandSpec, LaunchSpec,
    ProgressEvent, RuntimeAsset, RuntimeCatalog, RuntimeKind, RuntimeManager, SandboxContext,
    SandboxDriver, WinUserlandSandbox,
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::net::TcpListener;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut buf);
        let options = SimpleFileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    buf.into_inner()
}

#[tokio::test]
async fn downloads_verifies_sha256_falls_back_on_mirror_and_rejects_corrupt_artifact() {
    let good_payload = b"fake-uv-binary-payload-v1".to_vec();
    let good_hash = sha256_hex(&good_payload);
    let good_hits = Arc::new(AtomicUsize::new(0));
    let china_hits = Arc::new(AtomicUsize::new(0));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let payload_for_global = good_payload.clone();
    let payload_for_china = good_payload.clone();
    let global_hits_c = Arc::clone(&good_hits);
    let china_hits_c = Arc::clone(&china_hits);
    let app = Router::new()
        .route("/broken", get(|| async { StatusCode::SERVICE_UNAVAILABLE }))
        .route(
            "/good.exe",
            get(move || {
                let payload = payload_for_global.clone();
                let hits = Arc::clone(&global_hits_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    payload
                }
            }),
        )
        .route(
            "/china.exe",
            get(move || {
                let payload = payload_for_china.clone();
                let hits = Arc::clone(&china_hits_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    payload
                }
            }),
        )
        .route("/corrupt.exe", get(|| async { b"tampered-bytes".to_vec() }));
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    root.ensure_layout().unwrap();

    // 1. Primary fails -> falls back to secondary -> SHA256 passes -> cached on 2nd call
    let catalog = RuntimeCatalog::from_assets(vec![RuntimeAsset {
        kind: RuntimeKind::Uv,
        version: "0.9.0".into(),
        urls_global: vec![
            format!("http://127.0.0.1:{port}/broken"),
            format!("http://127.0.0.1:{port}/good.exe"),
        ],
        urls_china: vec![format!("http://127.0.0.1:{port}/china.exe")],
        sha256: good_hash.clone(),
        archive_type: ArchiveType::RawBinary,
        binary_rel_path: "uv.exe".into(),
    }]);
    let mgr = RuntimeManager::new(root.clone(), catalog);
    let events: Arc<Mutex<Vec<ProgressEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_sink = Arc::clone(&events);
    let sink = Arc::new(move |ev: ProgressEvent| {
        events_sink.lock().unwrap().push(ev);
    });
    let bin = mgr
        .ensure_runtime(RuntimeKind::Uv, MirrorPreset::Global, Some(sink))
        .await
        .unwrap();
    assert!(bin.is_file());
    assert_eq!(std::fs::read(&bin).unwrap(), good_payload);
    assert_eq!(good_hits.load(Ordering::SeqCst), 1);
    assert!(!events.lock().unwrap().is_empty());

    // 2nd call hits cache without re-downloading
    let bin2 = mgr
        .ensure_runtime(RuntimeKind::Uv, MirrorPreset::Global, None)
        .await
        .unwrap();
    assert_eq!(bin2, bin);
    assert_eq!(good_hits.load(Ordering::SeqCst), 1);

    let statuses = mgr.status_all();
    assert_eq!(statuses.len(), 1);
    assert!(statuses[0].installed);
    assert_eq!(statuses[0].installed_version.as_deref(), Some("0.9.0"));

    // China preset tries urls_china first before urls_global
    let china_root = FictilRoot::new(tmp.path().join("FictilChina")).unwrap();
    let china_catalog = RuntimeCatalog::from_assets(vec![RuntimeAsset {
        kind: RuntimeKind::Uv,
        version: "0.9.0".into(),
        urls_global: vec![format!("http://127.0.0.1:{port}/broken")],
        urls_china: vec![format!("http://127.0.0.1:{port}/china.exe")],
        sha256: good_hash.clone(),
        archive_type: ArchiveType::RawBinary,
        binary_rel_path: "uv.exe".into(),
    }]);
    let china_mgr = RuntimeManager::new(china_root, china_catalog);
    let china_bin = china_mgr
        .ensure_runtime(RuntimeKind::Uv, MirrorPreset::China, None)
        .await
        .unwrap();
    assert!(china_bin.is_file());
    assert_eq!(china_hits.load(Ordering::SeqCst), 1);

    // 2. Corrupt SHA256 is rejected and leaves no broken target binary or temp leftovers
    let bad_catalog = RuntimeCatalog::from_assets(vec![RuntimeAsset {
        kind: RuntimeKind::Pnpm,
        version: "10.0.0".into(),
        urls_global: vec![format!("http://127.0.0.1:{port}/corrupt.exe")],
        urls_china: vec![],
        sha256: good_hash,
        archive_type: ArchiveType::RawBinary,
        binary_rel_path: "pnpm.exe".into(),
    }]);
    let bad_mgr = RuntimeManager::new(root.clone(), bad_catalog);
    assert!(bad_mgr
        .ensure_runtime(RuntimeKind::Pnpm, MirrorPreset::Global, None)
        .await
        .is_err());
    assert!(!root.runtimes_dir().join("pnpm/pnpm.exe").exists());
    assert_eq!(std::fs::read_dir(root.temp_dir()).unwrap().count(), 0);

    // 3. Same-volume NTFS hardlink verification without admin privileges
    let sb = root.sandbox_dir("hltest");
    std::fs::create_dir_all(&sb).unwrap();
    verify_same_volume_hardlink(&root.store_dir(), &sb).unwrap();
    assert_eq!(std::fs::read_dir(root.store_dir()).unwrap().count(), 0);
    assert_eq!(std::fs::read_dir(&sb).unwrap().count(), 0);

    srv.abort();
}

#[tokio::test]
async fn extracts_valid_zip_and_rejects_zip_slip() {
    let valid_zip = build_zip(&[
        ("cmd/git.exe", b"fake-git-binary"),
        ("mingw64/README.txt", b"hello"),
    ]);
    let valid_hash = sha256_hex(&valid_zip);

    let slip_zip = build_zip(&[
        ("../escaped.txt", b"malicious"),
        ("node.exe", b"fake-node"),
    ]);
    let slip_hash = sha256_hex(&slip_zip);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let valid_c = valid_zip.clone();
    let slip_c = slip_zip.clone();
    let app = Router::new()
        .route("/git.zip", get(move || async move { valid_c.clone() }))
        .route("/slip.zip", get(move || async move { slip_c.clone() }));
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    let catalog = RuntimeCatalog::from_assets(vec![
        RuntimeAsset {
            kind: RuntimeKind::MinGit,
            version: "2.48.0".into(),
            urls_global: vec![format!("http://127.0.0.1:{port}/git.zip")],
            urls_china: vec![],
            sha256: valid_hash,
            archive_type: ArchiveType::Zip,
            binary_rel_path: "cmd/git.exe".into(),
        },
        RuntimeAsset {
            kind: RuntimeKind::Node,
            version: "22.14.0".into(),
            urls_global: vec![format!("http://127.0.0.1:{port}/slip.zip")],
            urls_china: vec![],
            sha256: slip_hash,
            archive_type: ArchiveType::Zip,
            binary_rel_path: "node.exe".into(),
        },
    ]);
    let mgr = RuntimeManager::new(root.clone(), catalog);

    let git_bin = mgr
        .ensure_runtime(RuntimeKind::MinGit, MirrorPreset::Global, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&git_bin).unwrap(), b"fake-git-binary");

    let slip_err = mgr
        .ensure_runtime(RuntimeKind::Node, MirrorPreset::Global, None)
        .await;
    assert!(slip_err.is_err());
    assert!(!root.runtimes_dir().join("escaped.txt").exists());
    assert!(!root.runtimes_dir().join("node/node.exe").exists());
    assert_eq!(std::fs::read_dir(root.temp_dir()).unwrap().count(), 0);

    srv.abort();
}

#[tokio::test]
async fn flattens_single_top_level_node_zip_dir_to_runtimes_node_root() {
    let node_zip = build_zip(&[
        ("node-v22.14.0-win-x64/node.exe", b"fake-node-v22"),
        ("node-v22.14.0-win-x64/node_modules/npm/bin/npm.cmd", b"@echo ok"),
    ]);
    let node_hash = sha256_hex(&node_zip);

    let default_node = RuntimeCatalog::default_windows_x64()
        .get(RuntimeKind::Node)
        .cloned()
        .unwrap();
    assert_eq!(default_node.binary_rel_path, "node.exe");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let node_c = node_zip.clone();
    let app = Router::new().route("/node.zip", get(move || async move { node_c.clone() }));
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    let catalog = RuntimeCatalog::from_assets(vec![RuntimeAsset {
        kind: RuntimeKind::Node,
        version: "22.14.0".into(),
        urls_global: vec![format!("http://127.0.0.1:{port}/node.zip")],
        urls_china: vec![],
        sha256: node_hash,
        archive_type: ArchiveType::Zip,
        binary_rel_path: "node.exe".into(),
    }]);
    let mgr = RuntimeManager::new(root.clone(), catalog);
    let node_bin = mgr
        .ensure_runtime(RuntimeKind::Node, MirrorPreset::Global, None)
        .await
        .unwrap();

    let expected_bin = root.runtimes_dir().join("node").join("node.exe");
    assert_eq!(node_bin, expected_bin);
    assert_eq!(std::fs::read(&expected_bin).unwrap(), b"fake-node-v22");
    assert!(root
        .runtimes_dir()
        .join("node/node_modules/npm/bin/npm.cmd")
        .is_file());
    assert!(!root
        .runtimes_dir()
        .join("node/node-v22.14.0-win-x64")
        .exists());
    assert_eq!(std::fs::read_dir(root.temp_dir()).unwrap().count(), 0);

    srv.abort();
}

#[tokio::test]
async fn win_userland_sandbox_resolves_managed_runtime_execs_and_terminates_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    root.ensure_layout().unwrap();

    // Stage a real executable (python + adjacent runtime DLLs) as managed RuntimeKind::Uv
    // to verify bare-name resolution against <FictilRoot>/runtimes/ rather than parent PATH.
    let python_exe = std::process::Command::new("python")
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .unwrap();
    let python_path = PathBuf::from(String::from_utf8(python_exe.stdout).unwrap().trim());
    let python_home = python_path.parent().unwrap();
    let uv_dir = root.runtimes_dir().join("uv");
    std::fs::create_dir_all(&uv_dir).unwrap();
    std::fs::copy(&python_path, uv_dir.join("uv.exe")).unwrap();
    for entry in std::fs::read_dir(python_home).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("dll")) {
            std::fs::copy(&path, uv_dir.join(entry.file_name())).unwrap();
        }
    }
    std::fs::write(uv_dir.join(".version"), "test-1.0").unwrap();

    let catalog = RuntimeCatalog::from_assets(vec![RuntimeAsset {
        kind: RuntimeKind::Uv,
        version: "test-1.0".into(),
        urls_global: vec![],
        urls_china: vec![],
        sha256: "0".repeat(64),
        archive_type: ArchiveType::RawBinary,
        binary_rel_path: "uv.exe".into(),
    }]);

    let settings = Settings::default();
    let driver = WinUserlandSandbox::with_catalog(root.clone(), settings.clone(), catalog);
    assert_eq!(driver.id(), "win-userland");
    let caps = driver.capabilities();
    assert!(caps.supports_hardlinks);
    assert!(caps.supports_job_objects);
    assert!(caps.supports_gui_windows);

    // Stage cached managed Python under <FictilRoot>/store/uv-python so ensure_runtimes stays offline.
    let cached_py_dir = root
        .store_dir()
        .join("uv-python")
        .join("cpython-3.12.0-windows-x86_64-none");
    std::fs::create_dir_all(&cached_py_dir).unwrap();
    std::fs::write(cached_py_dir.join("python.exe"), b"cached-python").unwrap();

    // Cached runtime passes ensure_runtimes without hitting network
    driver
        .ensure_runtimes(
            &RuntimeSpec {
                node: None,
                python: Some("3.12".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();

    let sandbox_dir = root.sandbox_dir("demo1");
    std::fs::create_dir_all(&sandbox_dir).unwrap();
    let mut extra_env = HashMap::new();
    extra_env.insert(
        "PYTHONHOME".into(),
        python_home.to_string_lossy().into_owned(),
    );
    let ctx = SandboxContext {
        app_id: "demo1".into(),
        sandbox_dir: sandbox_dir.clone(),
        manifest: FictilManifest::sample_web("demo1", "Demo"),
        settings,
        extra_env,
    };

    // exec_command resolves bare "uv" to <FictilRoot>/runtimes/uv/uv.exe
    let out = driver
        .exec_command(
            &ctx,
            CommandSpec {
                program: PathBuf::from("uv"),
                args: vec!["-c".into(), "import sys; print(sys.executable)".into()],
                cwd: sandbox_dir.clone(),
                env: HashMap::new(),
                timeout: Duration::from_secs(10),
                hide_window: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(out.exit_code, 0, "stderr: {}", out.stderr);
    let expected_exe = uv_dir.join("uv.exe").to_string_lossy().to_ascii_lowercase();
    assert_eq!(out.stdout.trim().to_ascii_lowercase(), expected_exe);

    // exec_command enforces timeout and kills spawned process tree
    let timeout_err = driver
        .exec_command(
            &ctx,
            CommandSpec {
                program: PathBuf::from("uv"),
                args: vec!["-c".into(), "import time; time.sleep(30)".into()],
                cwd: sandbox_dir.clone(),
                env: HashMap::new(),
                timeout: Duration::from_millis(300),
                hide_window: true,
            },
        )
        .await;
    assert!(matches!(
        timeout_err,
        Err(fictil_sandbox::SandboxError::Timeout(_))
    ));

    // launch_app substitutes {{PORT}}, injects PORT env, tracks PID, and terminates tree
    let port_file = sandbox_dir.join("seen_port.txt");
    let handle = driver
        .launch_app(
            &ctx,
            &LaunchSpec {
                program: PathBuf::from("uv"),
                args: vec![
                    "-c".into(),
                    format!(
                        "import os, sys, time; open(r'{}', 'w').write(sys.argv[1] + ':' + os.environ.get('PORT', '')); time.sleep(60)",
                        port_file.display()
                    ),
                    "{{PORT}}".into(),
                ],
                cwd: sandbox_dir,
                env: HashMap::new(),
                hide_window: true,
                allocate_port: true,
                log_file: None,
            },
        )
        .await
        .unwrap();
    let allocated_port = handle.port.unwrap();
    let pids = driver.list_pids(&handle.id).await.unwrap();
    assert!(pids.contains(&handle.root_pid));
    assert!(is_pid_alive(handle.root_pid));

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !port_file.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let seen = std::fs::read_to_string(&port_file).unwrap();
    assert_eq!(seen, format!("{allocated_port}:{allocated_port}"));

    driver.terminate_tree(&handle.id).await.unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(!is_pid_alive(handle.root_pid));
    assert!(driver.list_pids(&handle.id).await.is_err());
}

#[test]
fn default_windows_x64_catalog_pins_valid_sha256_digests() {
    let catalog = RuntimeCatalog::default_windows_x64();
    let assets = catalog.assets();
    assert_eq!(assets.len(), 4);
    for kind in [
        RuntimeKind::Uv,
        RuntimeKind::Node,
        RuntimeKind::Pnpm,
        RuntimeKind::MinGit,
    ] {
        let asset = catalog
            .get(kind)
            .unwrap_or_else(|| panic!("missing catalog asset for {kind}"));
        assert_eq!(
            asset.sha256.len(),
            64,
            "expected 64-char sha256 for {kind}, got {:?}",
            asset.sha256
        );
        assert!(
            asset.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
            "expected hex sha256 for {kind}, got {:?}",
            asset.sha256
        );
    }
}

#[test]
fn resolve_installed_requires_matching_version_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    let catalog = RuntimeCatalog::from_assets(vec![RuntimeAsset {
        kind: RuntimeKind::Uv,
        version: "0.9.0".into(),
        urls_global: vec![],
        urls_china: vec![],
        sha256: "a".repeat(64),
        archive_type: ArchiveType::RawBinary,
        binary_rel_path: "uv.exe".into(),
    }]);
    let mgr = RuntimeManager::new(root.clone(), catalog);
    let uv_dir = root.runtimes_dir().join("uv");
    let uv_bin = uv_dir.join("uv.exe");
    std::fs::create_dir_all(&uv_dir).unwrap();
    std::fs::write(&uv_bin, b"fake").unwrap();

    // Missing .version marker -> None
    assert_eq!(mgr.resolve_installed(RuntimeKind::Uv), None);

    // Mismatched .version marker -> None
    std::fs::write(uv_dir.join(".version"), "0.8.0").unwrap();
    assert_eq!(mgr.resolve_installed(RuntimeKind::Uv), None);

    // Matching .version marker -> Some(path)
    std::fs::write(uv_dir.join(".version"), "0.9.0\n").unwrap();
    assert_eq!(mgr.resolve_installed(RuntimeKind::Uv), Some(uv_bin));
}

#[tokio::test]
async fn ensure_runtime_with_config_rewrites_github_urls_for_custom_proxy_prefix() {
    let payload = b"proxied-uv-binary".to_vec();
    let digest = sha256_hex(&payload);
    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let proxy_hits_c = Arc::clone(&proxy_hits);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let payload_c = payload.clone();
    let app = Router::new().route(
        "/https://github.com/astral-sh/uv/releases/download/0.9.0/uv.exe",
        get(move || {
            let body = payload_c.clone();
            let hits = Arc::clone(&proxy_hits_c);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                body
            }
        }),
    );
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    let catalog = RuntimeCatalog::from_assets(vec![RuntimeAsset {
        kind: RuntimeKind::Uv,
        version: "0.9.0".into(),
        urls_global: vec![
            "https://github.com/astral-sh/uv/releases/download/0.9.0/uv.exe".into(),
        ],
        urls_china: vec![],
        sha256: digest,
        archive_type: ArchiveType::RawBinary,
        binary_rel_path: "uv.exe".into(),
    }]);
    let mgr = RuntimeManager::new(root, catalog);
    let mirror_cfg = MirrorConfig {
        github_proxy_prefix: Some(format!("http://127.0.0.1:{port}/")),
        ..MirrorConfig::default()
    };

    let bin = mgr
        .ensure_runtime_with_config(RuntimeKind::Uv, MirrorPreset::Custom, &mirror_cfg, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&bin).unwrap(), payload);
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 1);

    srv.abort();
}

#[test]
fn toolchain_id_validates_format_and_bridges_legacy_runtime_kind() {
    use fictil_sandbox::{TargetTriple, ToolchainCatalog, ToolchainId};

    let go = ToolchainId::new("Go").unwrap();
    assert_eq!(go.as_str(), "go");

    let node_id = ToolchainId::from(RuntimeKind::Node);
    assert_eq!(node_id.as_str(), "node");
    assert_eq!(RuntimeKind::try_from(&node_id).unwrap(), RuntimeKind::Node);

    let git_id = ToolchainId::from(RuntimeKind::MinGit);
    assert_eq!(git_id.as_str(), "git");
    assert_eq!(RuntimeKind::try_from(&git_id).unwrap(), RuntimeKind::MinGit);

    for bad in ["", "   ", "../go", "a/b", "a\\b", "-lead", "go tool"] {
        assert!(
            ToolchainId::new(bad).is_err(),
            "expected invalid toolchain id {bad:?} to fail"
        );
    }

    let catalog = ToolchainCatalog::from_runtime_catalog(
        &RuntimeCatalog::default_windows_x64(),
        TargetTriple::WindowsX64,
    );
    assert_eq!(catalog.target(), TargetTriple::WindowsX64);
    assert!(catalog.get("uv").is_some());
    assert!(catalog.get("node").is_some());
    assert!(catalog.get("pnpm").is_some());
    assert!(catalog.get("git").is_some());
    assert_eq!(catalog.descriptors().len(), 4);
}
