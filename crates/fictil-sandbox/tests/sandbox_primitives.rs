use fictil_core::{FictilRoot, MirrorPreset, Settings};
use fictil_sandbox::{EnvBuilder, JobObjectGuard, PortBroker};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn env_builder_redirects_all_host_vars_and_injects_china_mirrors() {
    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    root.ensure_layout().unwrap();
    let sandbox = root.sandbox_dir("a1b2c3d4");
    let mut settings = Settings::default();
    settings.mirror_preset = MirrorPreset::China;

    let env = EnvBuilder::build(&root, &sandbox, &settings, &HashMap::new());
    assert!(env["HOME"].starts_with(&sandbox.join("userdata").to_string_lossy().to_string()));
    assert_eq!(
        env["APPDATA"],
        sandbox
            .join("userdata")
            .join("appdata")
            .join("roaming")
            .to_string_lossy()
    );
    assert_eq!(
        env["LOCALAPPDATA"],
        sandbox
            .join("userdata")
            .join("appdata")
            .join("local")
            .to_string_lossy()
    );
    assert_eq!(env["TEMP"], sandbox.join("temp").to_string_lossy());
    assert_eq!(
        env["UV_CACHE_DIR"],
        root.store_dir().join("uv-cache").to_string_lossy()
    );
    assert_eq!(
        env["PNPM_STORE_DIR"],
        root.store_dir().join("pnpm-store").to_string_lossy()
    );
    assert!(env["PYTHONPATH"].contains(
        &root
            .shims_dir()
            .join("python")
            .to_string_lossy()
            .to_string()
    ));
    assert!(
        env["UV_INDEX_URL"].contains("tuna")
            || env["UV_INDEX_URL"].contains("aliyun")
            || env["UV_INDEX_URL"].contains("mirror")
    );
    assert!(env["NO_PROXY"].contains(".fictil.local"));
}

#[test]
fn job_object_kills_detached_grandchild_process_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("grandchild.pid");
    let script = format!(
        "import subprocess, sys, time; \
         p = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)']); \
         open(r'{}', 'w').write(str(p.pid)); \
         time.sleep(60)",
        pid_file.display()
    );

    let job = JobObjectGuard::create().unwrap();
    let python = PathBuf::from("python");
    let _child = job
        .spawn_child(
            &python,
            &["-c".into(), script],
            tmp.path(),
            &HashMap::new(),
            true,
        )
        .unwrap();

    // Wait up to 3s for grandchild PID file to appear
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !pid_file.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let grandchild_pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let pids_before = job.list_pids().unwrap();
    assert!(pids_before.contains(&grandchild_pid));

    job.terminate_tree().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(!fictil_sandbox::is_pid_alive(grandchild_pid));
}

#[test]
fn python_sitecustomize_shim_runs_safely_and_redirects_mock_platformdirs() {
    let tmp = tempfile::tempdir().unwrap();
    let fake_pkg = tmp.path().join("fake_site");
    std::fs::create_dir_all(&fake_pkg).unwrap();
    // Create a mock platformdirs module to verify shim monkeypatch cleanly
    std::fs::write(
        fake_pkg.join("platformdirs.py"),
        "def user_data_dir(appname=None, *a, **kw): return r'C:\\REAL_HOST_POLLUTION'\n\
         def user_config_dir(appname=None, *a, **kw): return r'C:\\REAL_HOST_POLLUTION'\n\
         def user_cache_dir(appname=None, *a, **kw): return r'C:\\REAL_HOST_POLLUTION'\n",
    )
    .unwrap();

    let repo_shim = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../shims/python");
    let userdata = tmp.path().join("userdata");
    std::fs::create_dir_all(&userdata).unwrap();

    // 1. Works cleanly without platformdirs/PySide6 installed
    let out_plain = Command::new("python")
        .args(["-c", "print('ok')"])
        .env("PYTHONPATH", &repo_shim)
        .env("FICTIL_DATA_DIR", &userdata)
        .output()
        .unwrap();
    assert!(
        out_plain.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_plain.stderr)
    );

    // 2. Redirects platformdirs when present
    let py_path = format!("{};{}", repo_shim.display(), fake_pkg.display());
    let out_patched = Command::new("python")
        .args(["-c", "import platformdirs; print(platformdirs.user_data_dir('demo'))"])
        .env("PYTHONPATH", py_path)
        .env("FICTIL_DATA_DIR", &userdata)
        .output()
        .unwrap();
    assert!(
        out_patched.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_patched.stderr)
    );
    let printed = String::from_utf8_lossy(&out_patched.stdout);
    assert!(
        printed
            .trim()
            .starts_with(&userdata.to_string_lossy().to_string()),
        "got: {printed}"
    );

    // 3. Configures mock PySide6.QtCore.QSettings lazily on import
    let qt_pkg = fake_pkg.join("PySide6");
    std::fs::create_dir_all(&qt_pkg).unwrap();
    std::fs::write(qt_pkg.join("__init__.py"), "").unwrap();
    std::fs::write(
        qt_pkg.join("QtCore.py"),
        "class QSettings:\n\
         \tclass Format:\n\
         \t\tIniFormat = 'INI'\n\
         \tclass Scope:\n\
         \t\tUserScope = 'USER'\n\
         \t\tSystemScope = 'SYS'\n\
         \tdefault_fmt = None\n\
         \tpaths = []\n\
         \t@classmethod\n\
         \tdef setDefaultFormat(cls, f): cls.default_fmt = f\n\
         \t@classmethod\n\
         \tdef setPath(cls, f, s, p): cls.paths.append((f, s, p))\n",
    )
    .unwrap();
    let py_qt_path = format!("{};{}", repo_shim.display(), fake_pkg.display());
    let out_qt = Command::new("python")
        .args([
            "-c",
            "from PySide6.QtCore import QSettings; print(QSettings.default_fmt, QSettings.paths)",
        ])
        .env("PYTHONPATH", py_qt_path)
        .env("FICTIL_DATA_DIR", &userdata)
        .output()
        .unwrap();
    assert!(
        out_qt.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_qt.stderr)
    );
    let qt_printed = String::from_utf8_lossy(&out_qt.stdout);
    let expected_qt_dir = userdata.join("qt-settings");
    assert!(qt_printed.contains("INI"), "got: {qt_printed}");
    assert!(
        qt_printed.contains(&expected_qt_dir.to_string_lossy().replace('\\', "\\\\")),
        "got: {qt_printed}"
    );
    assert!(expected_qt_dir.is_dir());
}

#[tokio::test]
async fn port_broker_allocates_free_port() {
    let port = PortBroker::allocate_loopback_port().unwrap();
    assert!(port >= 1024);
}

#[tokio::test]
async fn port_broker_waits_for_http_ready_and_times_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 512];
        let _ = sock.read(&mut buf).await;
        let _ = sock
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await;
    });

    PortBroker::wait_http_ready(&format!("http://127.0.0.1:{port}/health"), Duration::from_secs(2))
        .await
        .unwrap();
    srv.await.unwrap();

    let dead_port = PortBroker::allocate_loopback_port().unwrap();
    let err = PortBroker::wait_http_ready(
        &format!("http://127.0.0.1:{dead_port}/"),
        Duration::from_millis(250),
    )
    .await;
    assert!(err.is_err());
}

#[test]
fn job_object_spawn_child_with_log_captures_stdout_and_stderr_immediately() {
    let tmp = tempfile::tempdir().unwrap();
    let log_file = tmp.path().join("nested").join("logs").join("app.log");
    let job = JobObjectGuard::create().unwrap();
    let child = job
        .spawn_child_with_log(
            &PathBuf::from("python"),
            &[
                "-c".into(),
                "import sys; sys.stdout.write('hello-stdout\\n'); sys.stdout.flush(); \
                 sys.stderr.write('hello-stderr\\n'); sys.stderr.flush()"
                    .into(),
            ],
            tmp.path(),
            &HashMap::new(),
            true,
            Some(&log_file),
        )
        .unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(code) = child.try_wait().unwrap() {
            assert_eq!(code, 0);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "child did not exit in time"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    let content = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        content.contains("hello-stdout"),
        "expected stdout in log, got: {content:?}"
    );
    assert!(
        content.contains("hello-stderr"),
        "expected stderr in log, got: {content:?}"
    );
}

#[tokio::test]
async fn sandbox_driver_registry_routes_multiple_drivers_and_falls_back_gracefully() {
    use async_trait::async_trait;
    use fictil_core::{FictilRoot, IsolationLevel, RuntimeSpec, Settings};
    use fictil_sandbox::{
        CommandOutput, CommandSpec, LaunchSpec, ProgressSink, RunningSandboxHandle,
        SandboxCapabilities, SandboxContext, SandboxDriver, SandboxDriverRegistry, SandboxError,
        SandboxHandleId, WinUserlandSandbox,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    struct MockAppContainerDriver {
        terminated: Arc<AtomicBool>,
    }

    #[async_trait]
    impl SandboxDriver for MockAppContainerDriver {
        fn id(&self) -> &'static str {
            "win-appcontainer"
        }

        fn capabilities(&self) -> SandboxCapabilities {
            SandboxCapabilities {
                supports_hardlinks: true,
                supports_job_objects: true,
                supports_loopback_isolation: true,
                supports_gui_windows: true,
            }
        }

        async fn ensure_runtimes(
            &self,
            _spec: &RuntimeSpec,
            _progress: Option<ProgressSink>,
        ) -> Result<(), SandboxError> {
            Ok(())
        }

        async fn exec_command(
            &self,
            _ctx: &SandboxContext,
            _cmd: CommandSpec,
        ) -> Result<CommandOutput, SandboxError> {
            Ok(CommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }

        async fn launch_app(
            &self,
            _ctx: &SandboxContext,
            _launch_spec: &LaunchSpec,
        ) -> Result<RunningSandboxHandle, SandboxError> {
            Ok(RunningSandboxHandle {
                id: SandboxHandleId("mock-ac-1".into()),
                root_pid: 42,
                port: None,
            })
        }

        async fn list_pids(&self, _handle_id: &SandboxHandleId) -> Result<Vec<u32>, SandboxError> {
            Ok(vec![42])
        }

        async fn terminate_tree(&self, _handle_id: &SandboxHandleId) -> Result<(), SandboxError> {
            self.terminated.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
    let userland = Arc::new(WinUserlandSandbox::new(root, Settings::default()));
    let registry = SandboxDriverRegistry::with_win_userland(Arc::clone(&userland));

    // Before registering `win-appcontainer`, AppContainer falls back to default (`win-userland`).
    assert_eq!(
        registry
            .resolve_for_isolation(IsolationLevel::AppContainer)
            .unwrap()
            .id(),
        "win-userland"
    );

    let terminated = Arc::new(AtomicBool::new(false));
    let mock_ac = Arc::new(MockAppContainerDriver {
        terminated: Arc::clone(&terminated),
    });
    registry.register(mock_ac.clone());

    assert_eq!(
        registry
            .resolve_for_isolation(IsolationLevel::AppContainer)
            .unwrap()
            .id(),
        "win-appcontainer"
    );
    assert_eq!(
        registry
            .resolve_for_isolation(IsolationLevel::UserlandCompat)
            .unwrap()
            .id(),
        "win-userland"
    );
    let ids = registry.list_driver_ids();
    assert!(ids.iter().any(|id| id == "win-appcontainer"));
    assert!(ids.iter().any(|id| id == "win-userland"));

    // Default `graceful_stop` delegates to `terminate_tree`.
    mock_ac
        .graceful_stop(&SandboxHandleId("mock-ac-1".into()), Duration::from_secs(1))
        .await
        .unwrap();
    assert!(terminated.load(Ordering::SeqCst));
}
