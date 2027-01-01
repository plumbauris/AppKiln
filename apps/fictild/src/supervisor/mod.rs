mod build;
mod byok;
mod launch;
mod logs;
mod state;

pub(crate) use build::app_requires_backend;
pub(crate) use byok::{inject_manifest_byok_base_url_aliases, redact_byok_token_patterns};
pub(crate) use state::{is_reparse_or_symlink, is_safe_file_within};
pub use state::{
    load_and_normalize_manifest, GatewayHolder, LaunchOutcome, ManagedAppSupervisor,
    RebuildOutcome, ServeMode,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supervisor::build::validate_static_dist_target_lexical;
    use crate::supervisor::launch::{build_web_runner_args, focus_visible_window_for_pids};
    use crate::supervisor::logs::{
        read_log_lines_redacted, MAX_LOG_READ_BYTES, OVERSIZED_LOG_LINE_PLACEHOLDER,
    };
    use crate::supervisor::state::{webview2_user_data_dir, ManagedAppEntry};
    use crate::window_hub::WindowHub;
    use async_trait::async_trait;
    use fictil_core::{
        AppKind, AppLocalState, AppState, DeclaredPermissions, FictilManifest, FictilRoot,
        IsolationLevel, RuntimeSpec, SecretRedactor, Settings, REDACTED_PLACEHOLDER,
    };
    use fictil_gateway::GatewayServer;
    use fictil_sandbox::{
        CommandOutput, CommandSpec, LaunchSpec, ProgressSink, RunningSandboxHandle,
        SandboxCapabilities, SandboxContext, SandboxDriver, SandboxDriverRegistry, SandboxError,
        SandboxHandleId, WinUserlandSandbox, DRIVER_ID_WIN_APPCONTAINER, DRIVER_ID_WIN_USERLAND,
    };
    use fictil_window::BorderStyle;
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex as StdMutex};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_util::sync::CancellationToken;

    #[test]
    fn build_web_runner_args_passes_icon_only_when_safe_file_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let sb = tmp.path().join("sandbox");
        let fictil_dir = sb.join(".fictil");
        let udata = webview2_user_data_dir(&sb);
        fs::create_dir_all(&fictil_dir).unwrap();

        let args_without_icon = build_web_runner_args(
            "demo",
            "Demo",
            "http://demo.fictil.local",
            &udata,
            "http://127.0.0.1:9999/proxy.pac",
            1000,
            700,
            r"\\.\pipe\fictild-test",
            BorderStyle::new(true, 2),
            None,
            &sb,
            None,
        );
        assert!(
            !args_without_icon.iter().any(|a| a == "--icon"),
            "missing icon.ico must not emit --icon"
        );
        assert!(
            !args_without_icon.iter().any(|a| a == "--download-dir"),
            "None download_dir must not emit --download-dir"
        );

        let icon_path = fictil_dir.join("icon.ico");
        fs::write(&icon_path, b"ico-bytes").unwrap();
        let args_with_icon = build_web_runner_args(
            "demo",
            "Demo",
            "http://demo.fictil.local",
            &udata,
            "http://127.0.0.1:9999/proxy.pac",
            1000,
            700,
            r"\\.\pipe\fictild-test",
            BorderStyle::new(true, 2),
            Some(r"D:\Downloads\Fictil"),
            &sb,
            None,
        );
        let icon_idx = args_with_icon
            .iter()
            .position(|a| a == "--icon")
            .expect("safe icon.ico must emit --icon");
        assert_eq!(args_with_icon[icon_idx + 1], icon_path.as_os_str());
        let dl_idx = args_with_icon
            .iter()
            .position(|a| a == "--download-dir")
            .expect("configured download_dir must emit --download-dir");
        assert_eq!(args_with_icon[dl_idx + 1], r"D:\Downloads\Fictil");
    }

    #[tokio::test]
    async fn launch_app_focuses_already_running_static_dist_web_runner() {
        use fictil_ipc::{IpcServer, RpcError, RpcHandler};
        use serde_json::Value;

        struct FocusHandler {
            calls: Arc<StdMutex<Vec<String>>>,
        }

        #[async_trait]
        impl RpcHandler for FocusHandler {
            async fn handle(&self, method: &str, _params: Value) -> Result<Value, RpcError> {
                self.calls.lock().unwrap().push(method.to_string());
                Ok(serde_json::json!({ "ok": true }))
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let app_id = "focus-static";
        let sandbox_dir = root.try_sandbox_dir(app_id).unwrap();
        fs::create_dir_all(sandbox_dir.join("workspace")).unwrap();
        let manifest = FictilManifest::sample_web(app_id, "Focus Static");
        manifest
            .save(&sandbox_dir.join("fictil.manifest.json"))
            .unwrap();
        fictil_agent::save_approved_start(&sandbox_dir, &manifest).unwrap();

        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let settings = Settings::default();
        let driver = Arc::new(WinUserlandSandbox::new(root.clone(), settings.clone()));
        let supervisor = Arc::new(ManagedAppSupervisor::new(
            Some(driver),
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-focus-static".into(),
            CancellationToken::new(),
        ));

        let control_pipe = format!(r"\\.\pipe\fictil-runner-static-{}", uuid::Uuid::new_v4());
        let server = IpcServer::bind(&control_pipe).unwrap();
        let calls = Arc::new(StdMutex::new(Vec::new()));
        let handler = Arc::new(FocusHandler {
            calls: Arc::clone(&calls),
        });
        let shutdown = CancellationToken::new();
        let srv_shutdown = shutdown.clone();
        let srv_task = tokio::spawn(async move {
            let _ = server.serve(handler, srv_shutdown).await;
        });

        let window_hub = WindowHub::new();
        window_hub.register_control(
            app_id,
            5555,
            0,
            control_pipe,
            fictil_window::WindowMode::Web,
        );
        supervisor.apps.lock().unwrap().insert(
            app_id.to_string(),
            ManagedAppEntry {
                app_id: app_id.to_string(),
                kind: AppKind::Web,
                serve_mode: ServeMode::StaticDist,
                driver: None,
                handle_id: None,
                extra_handles: Vec::new(),
                graceful_close_timeout: Duration::from_secs(2),
                root_pid: 0,
                origin: Some(GatewayServer::app_origin(app_id)),
                runner_pid: Some(5555),
                runner_stop: None,
                runner_task: None,
                overlay_pid: None,
                overlay_stop: None,
                overlay_task: None,
                generation: 1,
                backend_watch_stop: CancellationToken::new(),
                backend_watch_task: None,
            },
        );

        let outcome = supervisor
            .launch_app(
                &root,
                &settings,
                app_id,
                Some(AppState::Installed),
                true,
                false,
                &window_hub,
            )
            .await
            .unwrap();
        assert_eq!(outcome.serve_mode, ServeMode::StaticDist);
        assert_eq!(outcome.runner_pid, Some(5555));
        assert_eq!(*calls.lock().unwrap(), vec!["focus_window".to_string()]);

        shutdown.cancel();
        let _ = srv_task.await;
        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }

    #[tokio::test]
    async fn launch_app_focuses_already_running_dev_server_web_runner() {
        use fictil_ipc::{IpcServer, RpcError, RpcHandler};
        use serde_json::Value;

        struct FocusHandler {
            calls: Arc<StdMutex<Vec<String>>>,
        }

        #[async_trait]
        impl RpcHandler for FocusHandler {
            async fn handle(&self, method: &str, _params: Value) -> Result<Value, RpcError> {
                self.calls.lock().unwrap().push(method.to_string());
                Ok(serde_json::json!({ "ok": true }))
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let app_id = "focus-dev";
        let sandbox_dir = root.try_sandbox_dir(app_id).unwrap();
        let workspace = sandbox_dir.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("keep.js"), "setTimeout(() => {}, 10000);\n").unwrap();
        let mut manifest = FictilManifest::sample_web(app_id, "Focus Dev");
        manifest.start.cmd = "node".into();
        manifest.start.args = vec!["keep.js".into()];
        manifest
            .save(&sandbox_dir.join("fictil.manifest.json"))
            .unwrap();
        fictil_agent::save_approved_start(&sandbox_dir, &manifest).unwrap();

        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let settings = Settings::default();
        let driver = Arc::new(WinUserlandSandbox::new(root.clone(), settings.clone()));
        let supervisor = Arc::new(ManagedAppSupervisor::new(
            Some(Arc::clone(&driver)),
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-focus-dev".into(),
            CancellationToken::new(),
        ));

        let sandbox_ctx = SandboxContext {
            app_id: app_id.to_string(),
            sandbox_dir: sandbox_dir.clone(),
            manifest: manifest.clone(),
            settings: settings.clone(),
            extra_env: HashMap::new(),
        };
        let handle = driver
            .launch_app(
                &sandbox_ctx,
                &LaunchSpec {
                    program: PathBuf::from("node"),
                    args: vec!["keep.js".into()],
                    cwd: workspace,
                    env: HashMap::new(),
                    hide_window: true,
                    allocate_port: true,
                    log_file: None,
                },
            )
            .await
            .unwrap();

        let control_pipe = format!(r"\\.\pipe\fictil-runner-dev-{}", uuid::Uuid::new_v4());
        let server = IpcServer::bind(&control_pipe).unwrap();
        let calls = Arc::new(StdMutex::new(Vec::new()));
        let handler = Arc::new(FocusHandler {
            calls: Arc::clone(&calls),
        });
        let shutdown = CancellationToken::new();
        let srv_shutdown = shutdown.clone();
        let srv_task = tokio::spawn(async move {
            let _ = server.serve(handler, srv_shutdown).await;
        });

        let window_hub = WindowHub::new();
        window_hub.register_control(
            app_id,
            6666,
            0,
            control_pipe,
            fictil_window::WindowMode::Web,
        );
        supervisor.apps.lock().unwrap().insert(
            app_id.to_string(),
            ManagedAppEntry {
                app_id: app_id.to_string(),
                kind: AppKind::Web,
                serve_mode: ServeMode::DevServer,
                driver: Some(Arc::clone(&driver) as Arc<dyn SandboxDriver>),
                handle_id: Some(handle.id.clone()),
                extra_handles: Vec::new(),
                graceful_close_timeout: Duration::from_secs(2),
                root_pid: handle.root_pid,
                origin: Some(GatewayServer::app_origin(app_id)),
                runner_pid: Some(6666),
                runner_stop: None,
                runner_task: None,
                overlay_pid: None,
                overlay_stop: None,
                overlay_task: None,
                generation: 1,
                backend_watch_stop: CancellationToken::new(),
                backend_watch_task: None,
            },
        );

        let outcome = supervisor
            .launch_app(
                &root,
                &settings,
                app_id,
                Some(AppState::Draft),
                true,
                false,
                &window_hub,
            )
            .await
            .unwrap();
        assert_eq!(outcome.serve_mode, ServeMode::DevServer);
        assert_eq!(outcome.runner_pid, Some(6666));
        assert_eq!(*calls.lock().unwrap(), vec!["focus_window".to_string()]);

        let _ = driver.terminate_tree(&handle.id).await;
        shutdown.cancel();
        let _ = srv_task.await;
        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }

    #[tokio::test]
    async fn supervisor_routes_launch_and_stop_through_driver_registry() {
        struct RecordingDriver {
            id: &'static str,
            port: u16,
            root_pid: u32,
            launched: StdMutex<Vec<String>>,
            terminated: StdMutex<Vec<String>>,
            active: StdMutex<HashMap<String, Vec<u32>>>,
            settings_updates: StdMutex<Vec<bool>>,
        }

        impl RecordingDriver {
            fn new(id: &'static str, port: u16, root_pid: u32) -> Self {
                Self {
                    id,
                    port,
                    root_pid,
                    launched: StdMutex::new(Vec::new()),
                    terminated: StdMutex::new(Vec::new()),
                    active: StdMutex::new(HashMap::new()),
                    settings_updates: StdMutex::new(Vec::new()),
                }
            }
        }

        #[async_trait]
        impl SandboxDriver for RecordingDriver {
            fn id(&self) -> &'static str {
                self.id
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
                ctx: &SandboxContext,
                _launch_spec: &LaunchSpec,
            ) -> Result<RunningSandboxHandle, SandboxError> {
                let hid = format!("{}-{}", self.id, ctx.app_id);
                self.launched.lock().unwrap().push(ctx.app_id.clone());
                self.active
                    .lock()
                    .unwrap()
                    .insert(hid.clone(), vec![self.root_pid]);
                Ok(RunningSandboxHandle {
                    id: SandboxHandleId(hid),
                    root_pid: self.root_pid,
                    port: Some(self.port),
                })
            }

            async fn list_pids(&self, handle_id: &SandboxHandleId) -> Result<Vec<u32>, SandboxError> {
                self.active
                    .lock()
                    .unwrap()
                    .get(&handle_id.0)
                    .cloned()
                    .ok_or_else(|| SandboxError::NotFound(handle_id.0.clone()))
            }

            async fn terminate_tree(&self, handle_id: &SandboxHandleId) -> Result<(), SandboxError> {
                self.active.lock().unwrap().remove(&handle_id.0);
                self.terminated.lock().unwrap().push(handle_id.0.clone());
                Ok(())
            }

            fn update_settings(&self, next: Settings) {
                self.settings_updates
                    .lock()
                    .unwrap()
                    .push(next.inherit_system_proxy);
            }
        }

        // Spin up a tiny HTTP responder so readiness probes pass instantaneously.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ready_port = listener.local_addr().unwrap().port();
        let http_shutdown = CancellationToken::new();
        let http_cancel = http_shutdown.clone();
        let http_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = http_cancel.cancelled() => break,
                    accepted = listener.accept() => {
                        if let Ok((mut stream, _)) = accepted {
                            tokio::spawn(async move {
                                let mut buf = [0u8; 512];
                                let _ = stream.read(&mut buf).await;
                                let _ = stream
                                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                                    .await;
                            });
                        }
                    }
                }
            }
        });

        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();

        let setup_app = |app_id: &str, isolation: IsolationLevel, driver_override: Option<&str>| {
            let sb = root.try_sandbox_dir(app_id).unwrap();
            let ws = sb.join("workspace");
            fs::create_dir_all(&ws).unwrap();
            fs::write(ws.join("server.js"), "console.log('ready');\n").unwrap();
            let mut manifest = FictilManifest::sample_web(app_id, app_id);
            manifest.start.cmd = "node".into();
            manifest.start.args = vec!["server.js".into()];
            manifest.declared_permissions = Some(DeclaredPermissions {
                isolation_level: isolation,
                ..DeclaredPermissions::default()
            });
            manifest.save(&sb.join("fictil.manifest.json")).unwrap();
            fictil_agent::save_approved_start(&sb, &manifest).unwrap();
            if let Some(drv_id) = driver_override {
                let state = AppLocalState {
                    driver_id: Some(drv_id.to_string()),
                    ..AppLocalState::default()
                };
                state
                    .save(&root.try_app_local_state_path(app_id).unwrap())
                    .unwrap();
            }
        };

        setup_app("app-userland", IsolationLevel::UserlandCompat, None);
        setup_app("app-container", IsolationLevel::AppContainer, None);
        setup_app(
            "app-local-override",
            IsolationLevel::UserlandCompat,
            Some(DRIVER_ID_WIN_APPCONTAINER),
        );

        let userland_drv = Arc::new(RecordingDriver::new(
            DRIVER_ID_WIN_USERLAND,
            ready_port,
            1001,
        ));
        let container_drv = Arc::new(RecordingDriver::new(
            DRIVER_ID_WIN_APPCONTAINER,
            ready_port,
            2002,
        ));
        let registry = Arc::new(SandboxDriverRegistry::new());
        registry.register(Arc::clone(&userland_drv) as Arc<dyn SandboxDriver>);
        registry.register(Arc::clone(&container_drv) as Arc<dyn SandboxDriver>);

        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let settings = Settings::default();
        let supervisor = Arc::new(ManagedAppSupervisor::with_registry(
            registry,
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-registry-test".into(),
            CancellationToken::new(),
        ));
        let window_hub = WindowHub::new();

        let out_u = supervisor
            .launch_app(
                &root,
                &settings,
                "app-userland",
                Some(AppState::Draft),
                false,
                false,
                &window_hub,
            )
            .await
            .unwrap();
        let out_c = supervisor
            .launch_app(
                &root,
                &settings,
                "app-container",
                Some(AppState::Draft),
                false,
                false,
                &window_hub,
            )
            .await
            .unwrap();
        let out_o = supervisor
            .launch_app(
                &root,
                &settings,
                "app-local-override",
                Some(AppState::Draft),
                false,
                false,
                &window_hub,
            )
            .await
            .unwrap();

        assert_eq!(out_u.root_pid, 1001);
        assert_eq!(out_c.root_pid, 2002);
        assert_eq!(out_o.root_pid, 2002);
        assert_eq!(
            *userland_drv.launched.lock().unwrap(),
            vec!["app-userland".to_string()]
        );
        assert_eq!(
            *container_drv.launched.lock().unwrap(),
            vec![
                "app-container".to_string(),
                "app-local-override".to_string()
            ]
        );
        assert_eq!(supervisor.running_app_pids("app-userland").await, vec![1001]);
        assert_eq!(
            supervisor.running_app_pids("app-container").await,
            vec![2002]
        );

        let mut updated_settings = settings.clone();
        updated_settings.inherit_system_proxy = false;
        supervisor.update_settings(updated_settings);
        assert_eq!(*userland_drv.settings_updates.lock().unwrap(), vec![false]);
        assert_eq!(*container_drv.settings_updates.lock().unwrap(), vec![false]);

        supervisor.stop_app("app-userland").await.unwrap();
        supervisor.stop_app("app-container").await.unwrap();
        supervisor.stop_app("app-local-override").await.unwrap();

        assert_eq!(
            *userland_drv.terminated.lock().unwrap(),
            vec!["win-userland-app-userland".to_string()]
        );
        assert_eq!(
            *container_drv.terminated.lock().unwrap(),
            vec![
                "win-appcontainer-app-container".to_string(),
                "win-appcontainer-app-local-override".to_string()
            ]
        );

        http_shutdown.cancel();
        let _ = http_task.await;
        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }

    #[test]
    fn focus_visible_window_for_empty_pids_returns_false() {
        assert!(!focus_visible_window_for_pids(&[]));
    }

    #[test]
    fn redact_byok_token_patterns_scrubs_ephemeral_tokens() {
        let input =
            "auth=Bearer fictil-tok-abcdef0123456789 next=fictil-tok-a_b-c literal=fictil-tok-";
        assert_eq!(
            redact_byok_token_patterns(input),
            "auth=Bearer [REDACTED_SECRET] next=[REDACTED_SECRET] literal=fictil-tok-"
        );
        assert_eq!(
            redact_byok_token_patterns("clean log line"),
            "clean log line"
        );
    }

    #[test]
    fn is_safe_file_within_accepts_regular_sandbox_file_and_rejects_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let sb = tmp.path().join("sandbox");
        let outside = tmp.path().join("outside.txt");
        fs::create_dir_all(sb.join(".fictil").join("logs")).unwrap();
        fs::write(&outside, "secret").unwrap();
        let log = sb.join(".fictil").join("logs").join("app.log");
        fs::write(&log, "ok").unwrap();

        assert!(is_safe_file_within(&sb, &log));
        assert!(!is_safe_file_within(&sb, &outside));
        assert!(!is_safe_file_within(&sb, &sb.join("..").join("outside.txt")));
        assert!(!is_safe_file_within(&sb, &sb.join("missing.log")));
    }

    #[test]
    fn webview2_user_data_dir_matches_sandbox_webview2_bucket() {
        let sb = Path::new(r"D:\Fictil\sandboxes\abc12345");
        assert_eq!(webview2_user_data_dir(sb), sb.join("webview2"));
    }

    #[test]
    fn read_log_lines_redacted_omits_oversized_single_line_secret() {
        let tmp = tempfile::tempdir().unwrap();
        let sb = tmp.path().join("sandbox");
        let log_dir = sb.join(".fictil").join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        let log_path = log_dir.join("app.log");
        let secret = "sk-app-oversized-single-line-secret-888888";
        let mut content = vec![b'B'; (MAX_LOG_READ_BYTES as usize) + 64];
        content.extend_from_slice(secret.as_bytes());
        fs::write(&log_path, content).unwrap();

        let redactor = SecretRedactor::new([secret.to_string()]);
        let lines = read_log_lines_redacted(&sb, &log_path, &redactor, 50);
        assert_eq!(lines, vec![OVERSIZED_LOG_LINE_PLACEHOLDER.to_string()]);
        assert!(!lines[0].contains(secret));
        assert!(!lines[0].contains("888888"));
    }

    #[test]
    fn read_log_lines_redacted_strips_ansi_after_redaction() {
        let tmp = tempfile::tempdir().unwrap();
        let sb = tmp.path().join("sandbox");
        let log_dir = sb.join(".fictil").join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        let log_path = log_dir.join("app.log");
        let secret = "sk-ansi-secret-value-42";
        let raw = format!(
            "\x1b[32m\x1b[1mVITE\x1b[22m v5.4.21\x1b[39m ready\n\x1b[33mkey={secret}\x1b[39m\n"
        );
        fs::write(&log_path, raw).unwrap();

        let redactor = SecretRedactor::new([secret.to_string()]);
        let lines = read_log_lines_redacted(&sb, &log_path, &redactor, 50);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "VITE v5.4.21 ready");
        assert!(!lines[1].contains('\x1b'));
        assert!(!lines[1].contains(secret));
        assert!(lines[1].contains(REDACTED_PLACEHOLDER));
    }

    #[tokio::test]
    async fn run_static_build_maps_timeout_to_inner_err_for_fallback_to_dev() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let app_id = "timeout-build";
        let sandbox_dir = root.try_sandbox_dir(app_id).unwrap();
        let workspace = sandbox_dir.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("build.js"), "setTimeout(() => {}, 5000);\n").unwrap();

        let mut manifest = FictilManifest::sample_web(app_id, "Timeout Build");
        manifest.build = Some(fictil_core::BuildSpec::static_web(
            "node",
            vec!["build.js".into()],
            "dist",
        ));

        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let settings = Settings::default();
        let driver = Arc::new(WinUserlandSandbox::new(root.clone(), settings.clone()));
        let supervisor = ManagedAppSupervisor::new(
            Some(driver),
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-build-timeout".into(),
            CancellationToken::new(),
        );

        let outer = supervisor
            .run_static_build_with_timeout(
                &root,
                &settings,
                app_id,
                &manifest,
                Duration::from_millis(150),
            )
            .await
            .expect("timeout must return Ok(Err(..)) so caller can fall back to dev_server");
        let err = outer.expect_err("timed-out build must fail inner result");
        assert!(
            err.to_ascii_lowercase().contains("timeout")
                || err.to_ascii_lowercase().contains("timed out"),
            "err: {err}"
        );

        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }

    #[test]
    fn validate_static_dist_rejects_windows_trailing_dots_and_spaces_for_protected_dirs() {
        let sb = Path::new(r"D:\Fictil\sandboxes\demo");
        for bad in [".git.", ".fictil ", "sub/.git.", "sub/.fictil. ", "...", "   ."] {
            let err = validate_static_dist_target_lexical(sb, bad)
                .expect_err(&format!("should reject {bad:?}"));
            assert!(
                err.contains("forbidden") || err.contains("empty") || err.contains("subdirectory"),
                "unexpected error for {bad:?}: {err}"
            );
        }
        assert!(validate_static_dist_target_lexical(sb, "dist").is_ok());
        assert!(validate_static_dist_target_lexical(sb, "apps/web/dist").is_ok());
    }

    #[tokio::test]
    async fn rebuild_and_switch_to_static_checks_deleting_and_returns_not_applicable_when_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let app_id = "stopped-build";
        let sandbox_dir = root.try_sandbox_dir(app_id).unwrap();
        let workspace = sandbox_dir.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(
            workspace.join("build.js"),
            "const fs = require('fs'); fs.mkdirSync('dist', { recursive: true }); fs.writeFileSync('dist/index.html', '<h1>ok</h1>');\n",
        )
        .unwrap();

        let mut manifest = FictilManifest::sample_web(app_id, "Stopped Build");
        manifest.build = Some(fictil_core::BuildSpec::static_web(
            "node",
            vec!["build.js".into()],
            "dist",
        ));
        fs::write(
            sandbox_dir.join("fictil.manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let settings = Settings::default();
        let driver = Arc::new(WinUserlandSandbox::new(root.clone(), settings.clone()));
        let supervisor = Arc::new(ManagedAppSupervisor::new(
            Some(driver),
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-rebuild-stopped".into(),
            CancellationToken::new(),
        ));

        let del_guard = supervisor.begin_delete(app_id);
        let del_err = supervisor
            .rebuild_and_switch_to_static(&root, &settings, app_id)
            .await
            .expect_err("rebuild must reject while deleting");
        assert!(del_err.contains("being deleted"), "err: {del_err}");
        drop(del_guard);

        let outcome = supervisor
            .rebuild_and_switch_to_static(&root, &settings, app_id)
            .await
            .expect("rebuild without active entry should succeed with NotApplicable");
        assert!(
            matches!(outcome, RebuildOutcome::NotApplicable),
            "expected NotApplicable when app is not active in supervisor, got {outcome:?}"
        );

        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }

    #[test]
    fn inject_manifest_byok_base_url_aliases_sets_valid_byok_alias_only() {
        let tmp = tempfile::tempdir().unwrap();
        let sandbox_dir = tmp.path().join("nextchat-sb");
        fs::create_dir_all(&sandbox_dir).unwrap();

        let mut manifest = FictilManifest::sample_web("nextchat", "NextChat");
        manifest.required_secrets = vec![
            fictil_core::SecretRequirement {
                env: "OPENAI_API_KEY".into(),
                label: "OpenAI API Key".into(),
                optional: false,
                supports_byok_proxy: true,
                byok_base_url_env: Some("BASE_URL".into()),
            },
            fictil_core::SecretRequirement {
                env: "CUSTOM_KEY".into(),
                label: "Custom Key".into(),
                optional: true,
                supports_byok_proxy: false,
                byok_base_url_env: Some("IGNORED_URL".into()),
            },
        ];
        manifest
            .save(&sandbox_dir.join("fictil.manifest.json"))
            .unwrap();
        fictil_agent::save_approved_start(&sandbox_dir, &manifest).unwrap();

        let mut extra_env = HashMap::new();
        inject_manifest_byok_base_url_aliases(
            &mut extra_env,
            &sandbox_dir,
            "http://127.0.0.1:41234/byok/tok/v1",
        );
        assert_eq!(
            extra_env.get("BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:41234/byok/tok/v1")
        );
        assert!(!extra_env.contains_key("IGNORED_URL"));
    }

    #[tokio::test]
    async fn run_binary_build_enforces_stage2_offline_appcontainer_and_verifies_output() {
        use fictil_core::{BuildSpec, ManifestCommand, NetworkPolicy, RuntimeSpec};
        use fictil_sandbox::{
            CommandOutput, CommandSpec, ProgressSink, SandboxCapabilities, SandboxDriverRegistry,
            SandboxError, SandboxHandleId, DRIVER_ID_WIN_APPCONTAINER, DRIVER_ID_WIN_USERLAND,
        };

        struct RecordingDriver {
            id: &'static str,
            recorded: Arc<StdMutex<Vec<(String, Option<NetworkPolicy>, Option<String>)>>>,
            create_output: Option<PathBuf>,
        }

        #[async_trait]
        impl SandboxDriver for RecordingDriver {
            fn id(&self) -> &'static str {
                self.id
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
                ctx: &SandboxContext,
                cmd: CommandSpec,
            ) -> Result<CommandOutput, SandboxError> {
                let net = ctx
                    .manifest
                    .declared_permissions
                    .as_ref()
                    .map(|p| p.network_policy);
                let proxy = ctx.extra_env.get("HTTP_PROXY").cloned();
                self.recorded
                    .lock()
                    .unwrap()
                    .push((self.id.to_string(), net, proxy));
                if let Some(ref out_file) = self.create_output {
                    if let Some(p) = out_file.parent() {
                        let _ = fs::create_dir_all(p);
                    }
                    let _ = fs::write(out_file, b"MZ-compiled-binary");
                }
                let _ = cmd;
                Ok(CommandOutput {
                    exit_code: 0,
                    stdout: "ok".into(),
                    stderr: String::new(),
                })
            }
            async fn launch_app(
                &self,
                _ctx: &SandboxContext,
                _launch_spec: &LaunchSpec,
            ) -> Result<fictil_sandbox::RunningSandboxHandle, SandboxError> {
                unreachable!()
            }
            async fn list_pids(&self, _id: &SandboxHandleId) -> Result<Vec<u32>, SandboxError> {
                Ok(Vec::new())
            }
            async fn terminate_tree(&self, _id: &SandboxHandleId) -> Result<(), SandboxError> {
                Ok(())
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let app_id = "go-offline-build";
        let sandbox_dir = root.try_sandbox_dir(app_id).unwrap();
        let ws = sandbox_dir.join("workspace");
        fs::create_dir_all(&ws).unwrap();

        let mut manifest = FictilManifest::sample_web(app_id, "Go Build");
        manifest.setup = vec![ManifestCommand {
            cmd: "go".into(),
            args: vec!["mod".into(), "download".into()],
            cwd: None,
            env: Default::default(),
        }];
        manifest.build = Some(BuildSpec::compiled_binary(
            "go",
            vec!["build".into(), "-o".into(), "bin/demo.exe".into(), ".".into()],
            "bin/demo.exe",
        ));
        manifest
            .save(&sandbox_dir.join("fictil.manifest.json"))
            .unwrap();
        fictil_agent::save_approved_start(&sandbox_dir, &manifest).unwrap();

        let recorded = Arc::new(StdMutex::new(Vec::new()));
        let reg = SandboxDriverRegistry::new();
        reg.register(Arc::new(RecordingDriver {
            id: DRIVER_ID_WIN_USERLAND,
            recorded: Arc::clone(&recorded),
            create_output: None,
        }));
        reg.register(Arc::new(RecordingDriver {
            id: DRIVER_ID_WIN_APPCONTAINER,
            recorded: Arc::clone(&recorded),
            create_output: Some(ws.join("bin/demo.exe")),
        }));

        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let supervisor = Arc::new(ManagedAppSupervisor::with_registry(
            Arc::new(reg),
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-m8c-build".into(),
            CancellationToken::new(),
        ));

        let built = supervisor
            .run_binary_build(&root, &Settings::default(), app_id, &manifest)
            .await
            .unwrap()
            .expect("binary build should succeed");
        assert!(built.ends_with(Path::new("bin").join("demo.exe")));

        let calls = recorded.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "expected Stage 1 fetch + Stage 2 compile");
        assert_eq!(calls[0].0, DRIVER_ID_WIN_USERLAND);
        assert!(
            calls[0].2.as_deref().is_some_and(|p| p.contains("127.0.0.1")),
            "Stage 1 fetch must route through local egress allowlist proxy: {:?}",
            calls[0]
        );
        assert_eq!(calls[1].0, DRIVER_ID_WIN_APPCONTAINER);
        assert_eq!(
            calls[1].1,
            Some(NetworkPolicy::Offline),
            "Stage 2 compile must run strictly Offline inside AppContainer"
        );

        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }

    #[tokio::test]
    async fn launch_app_starts_multi_service_graph_routes_prefixes_and_cleans_all_handles() {
        use fictil_core::{ReadinessSpec, RouteRule, ServiceSpec};

        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let app_id = "multi-svc";
        let sandbox_dir = root.try_sandbox_dir(app_id).unwrap();
        let ws = sandbox_dir.join("workspace");
        fs::create_dir_all(ws.join("dist")).unwrap();
        fs::write(ws.join("dist/index.html"), "<h1>Multi Static Frontend</h1>").unwrap();
        fs::write(
            ws.join("api.mjs"),
            r#"import http from 'node:http';
const port = Number(process.env.PORT);
http.createServer((req, res) => {
  res.writeHead(200, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify({ svc: 'api', url: req.url }));
}).listen(port, '127.0.0.1');
"#,
        )
        .unwrap();
        fs::write(
            ws.join("worker.mjs"),
            r#"import http from 'node:http';
const port = Number(process.env.PORT);
const apiPort = process.env.FICTIL_SERVICE_API_PORT || '';
http.createServer((req, res) => {
  res.writeHead(200, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify({ svc: 'worker', apiPort, url: req.url }));
}).listen(port, '127.0.0.1');
"#,
        )
        .unwrap();

        let mut manifest = FictilManifest::sample_web(app_id, "Multi Service Demo");
        manifest.services = vec![
            ServiceSpec {
                name: "worker".into(),
                cmd: "node".into(),
                args: vec!["worker.mjs".into()],
                cwd: None,
                env: Default::default(),
                readiness: Some(ReadinessSpec::Http {
                    url: "http://127.0.0.1:{{PORT}}/health".into(),
                    timeout_sec: 15,
                }),
                depends_on: vec!["api".into()],
            },
            ServiceSpec {
                name: "api".into(),
                cmd: "node".into(),
                args: vec!["api.mjs".into()],
                cwd: None,
                env: Default::default(),
                readiness: Some(ReadinessSpec::Http {
                    url: "http://127.0.0.1:{{PORT}}/health".into(),
                    timeout_sec: 15,
                }),
                depends_on: Vec::new(),
            },
        ];
        manifest.routes = vec![
            RouteRule {
                path_prefix: "/api".into(),
                service: Some("api".into()),
                static_dist: None,
                strip_prefix: true,
            },
            RouteRule {
                path_prefix: "/worker".into(),
                service: Some("worker".into()),
                static_dist: None,
                strip_prefix: false,
            },
            RouteRule {
                path_prefix: "/".into(),
                service: None,
                static_dist: Some("dist".into()),
                strip_prefix: false,
            },
        ];
        manifest
            .save(&sandbox_dir.join("fictil.manifest.json"))
            .unwrap();
        fictil_agent::save_approved_start(&sandbox_dir, &manifest).unwrap();

        let gw = GatewayServer::start().await.unwrap();
        let gw_port = gw.port();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let settings = Settings::default();
        let driver = Arc::new(WinUserlandSandbox::new(root.clone(), settings.clone()));
        let supervisor = Arc::new(ManagedAppSupervisor::new(
            Some(Arc::clone(&driver)),
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-m8c-multi".into(),
            CancellationToken::new(),
        ));
        let window_hub = WindowHub::new();

        let outcome = supervisor
            .launch_app(
                &root,
                &settings,
                app_id,
                Some(AppState::Installed),
                false,
                false,
                &window_hub,
            )
            .await
            .expect("multi-service launch should succeed");
        assert!(outcome.origin.is_some());

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let host = format!("{app_id}.fictil.local");

        let root_body = client
            .get(format!("http://127.0.0.1:{gw_port}/"))
            .header("Host", &host)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(root_body.contains("Multi Static Frontend"), "root: {root_body}");

        let api_json: serde_json::Value = client
            .get(format!("http://127.0.0.1:{gw_port}/api/ping"))
            .header("Host", &host)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(api_json["svc"], "api");
        assert_eq!(api_json["url"], "/ping");

        let worker_json: serde_json::Value = client
            .get(format!("http://127.0.0.1:{gw_port}/worker/info"))
            .header("Host", &host)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(worker_json["svc"], "worker");
        assert!(
            worker_json["apiPort"]
                .as_str()
                .is_some_and(|p| p.parse::<u16>().is_ok()),
            "expected apiPort injected into dependent worker service: {worker_json}"
        );

        supervisor.stop_app(app_id).await.unwrap();
        assert!(!supervisor.has_running_apps());

        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }
}
