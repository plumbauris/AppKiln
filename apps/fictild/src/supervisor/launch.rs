use crate::supervisor::build::{resolve_safe_output_binary, resolve_safe_static_dist};
use crate::supervisor::logs::read_log_lines_redacted;
use crate::supervisor::state::{
    is_safe_file_within, load_and_normalize_manifest, merge_command_env, redact_error_with_byok,
    webview2_user_data_dir, DenyAllPrompter, ExistingAppSnapshot, LaunchOutcome, ManagedAppEntry,
    ManagedAppSupervisor, ServeMode, EXIT_WATCH_POLL_INTERVAL, READINESS_EXIT_POLL_INTERVAL,
    RUNNER_SHUTDOWN_TIMEOUT,
};
use crate::window_hub::WindowHub;
use fictil_agent::{
    ensure_plain_userdata_dirs, is_safe_manifest_start_command, matches_approved_start,
    resolve_trusted_runtime_stem, wait_for_visible_window, PolicyDecision, ToolPolicyGate,
};
use fictil_core::{
    is_protected_manifest_env_key, AppKind, AppLocalState, AppMode, AppState, FictilManifest,
    FictilRoot, IsolationLevel, ReadinessSpec, ServiceSpec, Settings,
};
use fictil_gateway::{GatewayServer, PrefixRoute, RouteTarget, UpstreamTarget};
use fictil_sandbox::{
    derive_appcontainer_sid_string, FictilGuardClient, GuardPolicySpec, LaunchSpec, PortBroker,
    RunningSandboxHandle, SandboxContext, SandboxDriver, SandboxError, SandboxHandleId,
    DRIVER_ID_WIN_APPCONTAINER,
};
use fictil_window::{find_top_level_window_for_pids, BorderStyle, RunnerNetworkPolicy};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

impl ManagedAppSupervisor {
    pub async fn adopt_running(
        self: &Arc<Self>,
        app_id: String,
        kind: AppKind,
        driver: Arc<dyn SandboxDriver>,
        handle: RunningSandboxHandle,
    ) -> Result<Option<String>, String> {
        if self.is_shutting_down() {
            let _ = driver.terminate_tree(&handle.id).await;
            self.gateway.remove_route(&app_id);
            return Err("daemon is shutting down".into());
        }

        let origin = match kind {
            AppKind::Web | AppKind::Service => {
                let port = handle.port.ok_or_else(|| {
                    format!("web app '{app_id}' launched without an allocated loopback port")
                })?;
                if let Err(err) = self
                    .gateway
                    .set_route(&app_id, UpstreamTarget::HttpBackend { port })
                {
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err(err);
                }
                Some(GatewayServer::app_origin(&app_id))
            }
            AppKind::NativeGui | AppKind::Cli => None,
        };

        let adopt_res = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.is_shutting_down() {
                Err("daemon is shutting down".to_string())
            } else if self.is_deleting(&app_id) {
                Err(format!("app '{app_id}' is being deleted"))
            } else {
                let generation = self.next_generation.fetch_add(1, Ordering::SeqCst);
                let backend_watch_stop = CancellationToken::new();
                let watch_task = self.spawn_backend_watcher(
                    app_id.clone(),
                    generation,
                    Arc::clone(&driver),
                    handle.id.clone(),
                    backend_watch_stop.clone(),
                );
                let serve_mode = match kind {
                    AppKind::Web | AppKind::Service => ServeMode::DevServer,
                    AppKind::NativeGui | AppKind::Cli => ServeMode::NativeGui,
                };
                let entry = ManagedAppEntry {
                    app_id: app_id.clone(),
                    kind,
                    serve_mode,
                    driver: Some(Arc::clone(&driver)),
                    handle_id: Some(handle.id.clone()),
                    extra_handles: Vec::new(),
                    graceful_close_timeout: default_graceful_timeout(kind, None),
                    root_pid: handle.root_pid,
                    origin: origin.clone(),
                    runner_pid: None,
                    runner_stop: None,
                    runner_task: None,
                    overlay_pid: None,
                    overlay_stop: None,
                    overlay_task: None,
                    generation,
                    backend_watch_stop,
                    backend_watch_task: Some(watch_task),
                };
                Ok(apps.insert(app_id.clone(), entry))
            }
        };

        let previous = match adopt_res {
            Ok(prev) => prev,
            Err(err_msg) => {
                let _ = driver.terminate_tree(&handle.id).await;
                self.gateway.remove_route(&app_id);
                return Err(err_msg);
            }
        };

        if let Some(prev) = previous {
            let cleanup_drv = prev.driver.clone().unwrap_or_else(|| Arc::clone(&driver));
            cleanup_entry(cleanup_drv.as_ref(), prev).await;
        }

        Ok(origin)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn launch_app(
        self: &Arc<Self>,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
        app_state: Option<AppState>,
        open_window: bool,
        force_dev_mode: bool,
        window_hub: &WindowHub,
    ) -> Result<LaunchOutcome, String> {
        if self.is_shutting_down() {
            return Err("daemon is shutting down".into());
        }
        if self.default_driver().is_none() {
            return Err("fictil_root is not configured".to_string());
        }

        let launch_lock = self.app_launch_lock(app_id);
        let _guard = launch_lock.lock().await;

        if self.is_shutting_down() {
            return Err("daemon is shutting down".into());
        }
        if self.is_deleting(app_id) {
            return Err(format!("app '{app_id}' is being deleted"));
        }

        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        if !sandbox_dir.is_dir() {
            return Err(format!("sandbox not found for app '{app_id}'"));
        }
        let manifest = load_and_normalize_manifest(&sandbox_dir, app_id)?;
        let guard_running = if wants_appcontainer_loopback(root, app_id, &manifest) {
            FictilGuardClient::default()
                .query_status()
                .await
                .pipe_reachable
        } else {
            false
        };
        let (driver, _degraded_reason) = self
            .resolve_driver_for_app_with_guard(root, app_id, &manifest, guard_running)
            .ok_or_else(|| "fictil_root is not configured".to_string())?;

        // Check whether an instance of this app is already running.
        let existing = {
            let guard = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(app_id).map(|e| ExistingAppSnapshot {
                kind: e.kind,
                serve_mode: e.serve_mode,
                driver: e.driver.clone(),
                handle_id: e.handle_id.clone(),
                root_pid: e.root_pid,
                origin: e.origin.clone(),
                runner_pid: e.runner_pid,
                overlay_pid: e.overlay_pid,
                generation: e.generation,
            })
        };

        if let Some(snap) = existing {
            if snap.serve_mode == ServeMode::StaticDist {
                let mut runner_pid = snap.runner_pid;
                if open_window && runner_pid.is_none() {
                    let origin_url = snap
                        .origin
                        .clone()
                        .unwrap_or_else(|| GatewayServer::app_origin(app_id));
                    let (spawned_pid, stop_token, watch_task) = self.spawn_runner_window(
                        app_id,
                        snap.generation,
                        &manifest,
                        &sandbox_dir,
                        &origin_url,
                        settings,
                    )?;
                    let unattached = {
                        let mut guard = self
                            .apps
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        match guard.get_mut(app_id) {
                            Some(entry)
                                if entry.generation == snap.generation
                                    && !self.is_shutting_down() =>
                            {
                                entry.runner_pid = Some(spawned_pid);
                                entry.runner_stop = Some(stop_token);
                                entry.runner_task = Some(watch_task);
                                None
                            }
                            _ => Some((stop_token, watch_task)),
                        }
                    };
                    if let Some((stop_tok, task)) = unattached {
                        stop_tok.cancel();
                        let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
                    } else {
                        runner_pid = Some(spawned_pid);
                    }
                } else if open_window && snap.kind == AppKind::Web && runner_pid.is_some() {
                    if let Err(err) = window_hub.focus_window(app_id).await {
                        eprintln!("fictild: failed to focus runner window for '{app_id}': {err}");
                    }
                }
                return Ok(LaunchOutcome {
                    app_id: app_id.to_string(),
                    kind: snap.kind,
                    origin: snap.origin,
                    runner_pid,
                    root_pid: 0,
                    serve_mode: ServeMode::StaticDist,
                    surface: None,
                    widget_focused: false,
                });
            }

            let snap_driver = snap.driver.clone().unwrap_or_else(|| Arc::clone(&driver));
            let alive_pids = match snap.handle_id.as_ref() {
                Some(hid) => snap_driver.list_pids(hid).await.ok(),
                None => None,
            };
            let alive = alive_pids.as_ref().is_some_and(|pids| !pids.is_empty());
            if alive {
                let mut runner_pid = snap.runner_pid;
                if open_window && snap.kind == AppKind::NativeGui {
                    if let Some(pids) = alive_pids.as_deref() {
                        let pids_owned = pids.to_vec();
                        let found_hwnd = tokio::task::spawn_blocking(move || {
                            focus_visible_window_for_pids(&pids_owned);
                            find_top_level_window_for_pids(&pids_owned)
                        })
                        .await
                        .ok()
                        .flatten();
                        if snap.overlay_pid.is_none() {
                            if let Some(hwnd) = found_hwnd {
                                if let Ok((ov_pid, ov_stop, ov_task)) = self.spawn_overlay_runner(
                                    app_id,
                                    snap.generation,
                                    hwnd,
                                    settings,
                                ) {
                                    let unattached = {
                                        let mut guard = self
                                            .apps
                                            .lock()
                                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                                        match guard.get_mut(app_id) {
                                            Some(entry)
                                                if entry.generation == snap.generation
                                                    && !self.is_shutting_down() =>
                                            {
                                                entry.overlay_pid = Some(ov_pid);
                                                entry.overlay_stop = Some(ov_stop);
                                                entry.overlay_task = Some(ov_task);
                                                None
                                            }
                                            _ => Some((ov_stop, ov_task)),
                                        }
                                    };
                                    if let Some((stop_tok, task)) = unattached {
                                        stop_tok.cancel();
                                        let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task)
                                            .await;
                                    }
                                }
                            }
                        }
                    }
                }
                if open_window && snap.kind == AppKind::Web {
                    if runner_pid.is_none() {
                        let origin_url = snap
                            .origin
                            .clone()
                            .unwrap_or_else(|| GatewayServer::app_origin(app_id));
                        let (spawned_pid, stop_token, watch_task) = self.spawn_runner_window(
                            app_id,
                            snap.generation,
                            &manifest,
                            &sandbox_dir,
                            &origin_url,
                            settings,
                        )?;
                        let unattached = {
                            let mut guard = self
                                .apps
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            match guard.get_mut(app_id) {
                                Some(entry)
                                    if entry.generation == snap.generation
                                        && !self.is_shutting_down() =>
                                {
                                    entry.runner_pid = Some(spawned_pid);
                                    entry.runner_stop = Some(stop_token);
                                    entry.runner_task = Some(watch_task);
                                    None
                                }
                                _ => Some((stop_token, watch_task)),
                            }
                        };
                        if let Some((stop_tok, task)) = unattached {
                            stop_tok.cancel();
                            let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
                        } else {
                            runner_pid = Some(spawned_pid);
                        }
                    } else if let Err(err) = window_hub.focus_window(app_id).await {
                        eprintln!("fictild: failed to focus runner window for '{app_id}': {err}");
                    }
                }
                return Ok(LaunchOutcome {
                    app_id: app_id.to_string(),
                    kind: snap.kind,
                    origin: snap.origin,
                    runner_pid,
                    root_pid: snap.root_pid,
                    serve_mode: snap.serve_mode,
                    surface: None,
                    widget_focused: false,
                });
            }

            // Stale entry whose backend exited before the watcher pruned it.
            let stale = {
                let mut guard = self
                    .apps
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match guard.get(app_id) {
                    Some(entry) if entry.generation == snap.generation => guard.remove(app_id),
                    _ => None,
                }
            };
            if let Some(entry) = stale {
                self.gateway.remove_route(app_id);
                let cleanup_drv = entry.driver.clone().unwrap_or(snap_driver);
                cleanup_entry(cleanup_drv.as_ref(), entry).await;
            }
        }

        // Fast path: Installed single-process web apps with an existing safe staticDist/index.html
        // serve directly from fictil-gateway with zero dev-server child process.
        // Multi-service apps (`!manifest.services.is_empty()`) always start their service graph.
        if !force_dev_mode
            && app_state == Some(AppState::Installed)
            && manifest.kind == AppKind::Web
            && manifest.services.is_empty()
        {
            if let Some(static_dist) = manifest.build.as_ref().and_then(|b| b.static_dist_trimmed())
            {
                if let Ok(dist_dir) = resolve_safe_static_dist(&sandbox_dir, static_dist) {
                    self.gateway
                        .set_route(app_id, UpstreamTarget::StaticDir { path: dist_dir })?;
                    let origin = GatewayServer::app_origin(app_id);
                    let generation = self.next_generation.fetch_add(1, Ordering::SeqCst);
                    let mut runner_pid = None;
                    let mut runner_stop = None;
                    let mut runner_task = None;

                    if open_window {
                        match self.spawn_runner_window(
                            app_id,
                            generation,
                            &manifest,
                            &sandbox_dir,
                            &origin,
                            settings,
                        ) {
                            Ok((pid, stop_tok, task)) => {
                                runner_pid = Some(pid);
                                runner_stop = Some(stop_tok);
                                runner_task = Some(task);
                            }
                            Err(err) => {
                                self.gateway.remove_route(app_id);
                                return Err(err);
                            }
                        }
                    }

                    let insert_res = {
                        let mut apps = self
                            .apps
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if self.is_shutting_down() || self.is_deleting(app_id) {
                            Err((runner_stop, runner_task))
                        } else {
                            let entry = ManagedAppEntry {
                                app_id: app_id.to_string(),
                                kind: AppKind::Web,
                                serve_mode: ServeMode::StaticDist,
                                driver: Some(Arc::clone(&driver)),
                                handle_id: None,
                                extra_handles: Vec::new(),
                                graceful_close_timeout: manifest_graceful_timeout(&manifest),
                                root_pid: 0,
                                origin: Some(origin.clone()),
                                runner_pid,
                                runner_stop,
                                runner_task,
                                overlay_pid: None,
                                overlay_stop: None,
                                overlay_task: None,
                                generation,
                                backend_watch_stop: CancellationToken::new(),
                                backend_watch_task: None,
                            };
                            Ok(apps.insert(app_id.to_string(), entry))
                        }
                    };

                    return match insert_res {
                        Ok(previous) => {
                            if let Some(prev) = previous {
                                let cleanup_drv =
                                    prev.driver.clone().unwrap_or_else(|| Arc::clone(&driver));
                                cleanup_entry(cleanup_drv.as_ref(), prev).await;
                            }
                            Ok(LaunchOutcome {
                                app_id: app_id.to_string(),
                                kind: AppKind::Web,
                                origin: Some(origin),
                                runner_pid,
                                root_pid: 0,
                                serve_mode: ServeMode::StaticDist,
                                surface: None,
                                widget_focused: false,
                            })
                        }
                        Err((stop_tok, task)) => {
                            self.gateway.remove_route(app_id);
                            if let Some(stop_tok) = stop_tok {
                                stop_tok.cancel();
                            }
                            if let Some(task) = task {
                                let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
                            }
                            Err(if self.is_shutting_down() {
                                "daemon is shutting down".into()
                            } else {
                                "launch cancelled".into()
                            })
                        }
                    };
                }
            }
        }

        // Compiled source apps (`build.outputBinary`): auto-build inside two-stage offline
        // AppContainer sandbox if the expected compiled binary does not yet exist.
        if manifest.app_mode == AppMode::Source {
            if let Some(bin_rel) = manifest
                .build
                .as_ref()
                .and_then(|b| b.output_binary_trimmed())
            {
                if resolve_safe_output_binary(&sandbox_dir, bin_rel).is_err() {
                    match self
                        .run_binary_build(root, settings, app_id, &manifest)
                        .await?
                    {
                        Ok(_) => {}
                        Err(err) => return Err(format!("compiled app build failed: {err}")),
                    }
                }
            }
        }

        let (handle, extra_handles, multi_route_target, all_service_ports, cancel) =
            if !manifest.services.is_empty() {
                let (primary, extras, target, ports, cancel) = self
                    .start_multi_service_and_wait_ready(
                        root,
                        settings,
                        driver.as_ref(),
                        app_id,
                        &sandbox_dir,
                        &manifest,
                    )
                    .await?;
                (primary, extras, Some(target), ports, cancel)
            } else {
                let (primary, cancel) = self
                    .start_backend_and_wait_ready(
                        root,
                        settings,
                        driver.as_ref(),
                        app_id,
                        &sandbox_dir,
                        &manifest,
                    )
                    .await?;
                let ports: Vec<u16> = primary.port.into_iter().collect();
                (primary, Vec::new(), None, ports, cancel)
            };
        let _cancel_guard = self.register_in_flight_cancel(app_id, cancel.clone());

        // When running inside WinAppContainerSandbox with FictilGuard active, bind per-app
        // WFP loopback + egress confinement to the app's AppContainer SID and backend ports.
        if guard_running && driver.id() == DRIVER_ID_WIN_APPCONTAINER {
            if let Ok(sid) = derive_appcontainer_sid_string(app_id) {
                let effective_net = read_effective_runner_policy(root, app_id, &manifest)
                    .map(|p| p.policy)
                    .unwrap_or(fictil_core::NetworkPolicy::Allowlist);
                let _ = FictilGuardClient::default()
                    .apply_policy(&GuardPolicySpec {
                        app_id: app_id.to_string(),
                        appcontainer_sid: Some(sid),
                        app_exe_path: None,
                        network_policy: effective_net,
                        gateway_port: Some(self.gateway.port()),
                        allowed_loopback_ports: all_service_ports,
                    })
                    .await;
            }
        }

        let (origin, serve_mode) = match manifest.kind {
            AppKind::Web | AppKind::Service => {
                let target = if let Some(multi) = multi_route_target {
                    multi
                } else {
                    let Some(port) = handle.port else {
                        terminate_handle_group(driver.as_ref(), &handle.id, &extra_handles).await;
                        return Err("web app launched without an allocated loopback port".into());
                    };
                    UpstreamTarget::HttpBackend { port }
                };
                if let Err(err) = self.gateway.set_route(app_id, target) {
                    terminate_handle_group(driver.as_ref(), &handle.id, &extra_handles).await;
                    return Err(err);
                }
                (Some(GatewayServer::app_origin(app_id)), ServeMode::DevServer)
            }
            AppKind::NativeGui | AppKind::Cli => (None, ServeMode::NativeGui),
        };

        let generation = self.next_generation.fetch_add(1, Ordering::SeqCst);
        let mut runner_pid = None;
        let mut runner_stop = None;
        let mut runner_task = None;
        let mut overlay_pid = None;
        let mut overlay_stop = None;
        let mut overlay_task = None;

        if open_window && manifest.kind == AppKind::Web {
            let origin_url = origin
                .clone()
                .unwrap_or_else(|| GatewayServer::app_origin(app_id));
            match self.spawn_runner_window(
                app_id,
                generation,
                &manifest,
                &sandbox_dir,
                &origin_url,
                settings,
            ) {
                Ok((pid, stop_tok, task)) => {
                    runner_pid = Some(pid);
                    runner_stop = Some(stop_tok);
                    runner_task = Some(task);
                }
                Err(err) => {
                    self.gateway.remove_route(app_id);
                    terminate_handle_group(driver.as_ref(), &handle.id, &extra_handles).await;
                    return Err(err);
                }
            }
        } else if open_window && manifest.kind == AppKind::NativeGui {
            let pids = driver.list_pids(&handle.id).await.unwrap_or_default();
            let target_hwnd =
                tokio::task::spawn_blocking(move || find_top_level_window_for_pids(&pids))
                    .await
                    .ok()
                    .flatten();
            if let Some(hwnd) = target_hwnd {
                match self.spawn_overlay_runner(app_id, generation, hwnd, settings) {
                    Ok((pid, stop_tok, task)) => {
                        overlay_pid = Some(pid);
                        overlay_stop = Some(stop_tok);
                        overlay_task = Some(task);
                    }
                    Err(err) => {
                        eprintln!("fictild: failed to spawn overlay runner for '{app_id}': {err}");
                    }
                }
            }
        }

        // Re-check shutdown/cancel/delete WHILE holding `self.apps.lock()` so a
        // racing `shutdown_all()` or `stop_app()`/`delete_app()` can never miss this entry.
        let insert_res = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if cancel.is_cancelled() || self.is_shutting_down() || self.is_deleting(app_id) {
                Err((runner_stop, runner_task, overlay_stop, overlay_task))
            } else {
                let backend_watch_stop = CancellationToken::new();
                let backend_watch_task = self.spawn_backend_watcher(
                    app_id.to_string(),
                    generation,
                    Arc::clone(&driver),
                    handle.id.clone(),
                    backend_watch_stop.clone(),
                );
                let entry = ManagedAppEntry {
                    app_id: app_id.to_string(),
                    kind: manifest.kind,
                    serve_mode,
                    driver: Some(Arc::clone(&driver)),
                    handle_id: Some(handle.id.clone()),
                    extra_handles: extra_handles.clone(),
                    graceful_close_timeout: manifest_graceful_timeout(&manifest),
                    root_pid: handle.root_pid,
                    origin: origin.clone(),
                    runner_pid,
                    runner_stop,
                    runner_task,
                    overlay_pid,
                    overlay_stop,
                    overlay_task,
                    generation,
                    backend_watch_stop,
                    backend_watch_task: Some(backend_watch_task),
                };
                Ok(apps.insert(app_id.to_string(), entry))
            }
        };

        match insert_res {
            Ok(previous) => {
                if let Some(prev) = previous {
                    let cleanup_drv = prev.driver.clone().unwrap_or_else(|| Arc::clone(&driver));
                    cleanup_entry(cleanup_drv.as_ref(), prev).await;
                }
                Ok(LaunchOutcome {
                    app_id: app_id.to_string(),
                    kind: manifest.kind,
                    origin,
                    runner_pid,
                    root_pid: handle.root_pid,
                    serve_mode,
                    surface: None,
                    widget_focused: false,
                })
            }
            Err((stop_tok, task, ov_stop, ov_task)) => {
                self.gateway.remove_route(app_id);
                if let Some(stop_tok) = stop_tok {
                    stop_tok.cancel();
                }
                if let Some(ov_stop) = ov_stop {
                    ov_stop.cancel();
                }
                if let Some(task) = task {
                    let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
                }
                if let Some(task) = ov_task {
                    let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
                }
                terminate_handle_group(driver.as_ref(), &handle.id, &extra_handles).await;
                Err(if self.is_shutting_down() {
                    "daemon is shutting down".into()
                } else {
                    "launch cancelled".into()
                })
            }
        }
    }

    pub async fn ensure_dev_mode(
        self: &Arc<Self>,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
    ) -> Result<(ServeMode, bool), String> {
        if self.is_shutting_down() {
            return Err("daemon is shutting down".into());
        }
        if self.default_driver().is_none() {
            return Err("fictil_root is not configured".to_string());
        }
        let launch_lock = self.app_launch_lock(app_id);
        let _guard = launch_lock.lock().await;

        if self.is_shutting_down() {
            return Err("daemon is shutting down".into());
        }
        if self.is_deleting(app_id) {
            return Err(format!("app '{app_id}' is being deleted"));
        }

        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        if !sandbox_dir.is_dir() {
            return Err(format!("sandbox not found for app '{app_id}'"));
        }
        let manifest = load_and_normalize_manifest(&sandbox_dir, app_id)?;
        if manifest.kind == AppKind::NativeGui {
            return Ok((ServeMode::NativeGui, false));
        }
        let driver = self
            .resolve_driver_for_app(root, app_id, &manifest)
            .ok_or_else(|| "fictil_root is not configured".to_string())?;

        if self.is_shutting_down() {
            return Err("daemon is shutting down".into());
        }
        if self.is_deleting(app_id) {
            return Err(format!("app '{app_id}' is being deleted"));
        }

        let snapshot = {
            let apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            apps.get(app_id)
                .map(|e| (e.serve_mode, e.generation, e.handle_id.clone(), e.driver.clone()))
        };

        match snapshot {
            Some((ServeMode::DevServer, generation, Some(hid), prev_driver)) => {
                let check_driver = prev_driver.unwrap_or_else(|| Arc::clone(&driver));
                if check_driver
                    .list_pids(&hid)
                    .await
                    .is_ok_and(|p| !p.is_empty())
                {
                    return Ok((ServeMode::DevServer, false));
                }
                // Stale DevServer entry whose backend exited before the watcher pruned it:
                // start a fresh dev backend and swap it in without closing an open runner window.
                let (handle, cancel) = match self
                    .start_backend_and_wait_ready(
                        root,
                        settings,
                        driver.as_ref(),
                        app_id,
                        &sandbox_dir,
                        &manifest,
                    )
                    .await
                {
                    Ok(pair) => pair,
                    Err(err) => {
                        let stale = {
                            let mut apps = self
                                .apps
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            match apps.get(app_id) {
                                Some(entry)
                                    if entry.generation == generation
                                        && entry.handle_id.as_ref() == Some(&hid) =>
                                {
                                    apps.remove(app_id)
                                }
                                _ => None,
                            }
                        };
                        if let Some(entry) = stale {
                            self.gateway.remove_route(app_id);
                            let cleanup_drv = entry.driver.clone().unwrap_or(check_driver);
                            cleanup_entry(cleanup_drv.as_ref(), entry).await;
                        }
                        return Err(err);
                    }
                };
                let _cancel_guard = self.register_in_flight_cancel(app_id, cancel.clone());
                let Some(port) = handle.port else {
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err("web app launched without an allocated loopback port".into());
                };
                if let Err(err) = self
                    .gateway
                    .set_route(app_id, UpstreamTarget::HttpBackend { port })
                {
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err(err);
                }
                let swapped = {
                    let mut apps = self
                        .apps
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if cancel.is_cancelled() || self.is_shutting_down() || self.is_deleting(app_id)
                    {
                        None
                    } else if let Some(entry) = apps.get_mut(app_id) {
                        if entry.generation == generation && entry.handle_id.as_ref() == Some(&hid)
                        {
                            let old_driver = entry
                                .driver
                                .replace(Arc::clone(&driver))
                                .unwrap_or(check_driver);
                            let old_handle = entry.handle_id.replace(handle.id.clone());
                            let old_watch_stop = std::mem::replace(
                                &mut entry.backend_watch_stop,
                                CancellationToken::new(),
                            );
                            let watch_task = self.spawn_backend_watcher(
                                app_id.to_string(),
                                generation,
                                Arc::clone(&driver),
                                handle.id.clone(),
                                entry.backend_watch_stop.clone(),
                            );
                            let old_watch_task = entry.backend_watch_task.replace(watch_task);
                            entry.root_pid = handle.root_pid;
                            Some((old_driver, old_handle, old_watch_stop, old_watch_task))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                let Some((old_driver, old_handle, old_watch_stop, old_watch_task)) = swapped else {
                    self.gateway.remove_route(app_id);
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err("app state changed while restarting dev_server".into());
                };
                old_watch_stop.cancel();
                if let Some(old_hid) = old_handle {
                    let _ = old_driver.terminate_tree(&old_hid).await;
                }
                if let Some(task) = old_watch_task {
                    task.abort();
                    let _ = task.await;
                }
                Ok((ServeMode::DevServer, false))
            }
            Some((ServeMode::NativeGui, _, _, _)) => Ok((ServeMode::NativeGui, false)),
            Some((ServeMode::StaticDist, generation, _, _)) => {
                let (handle, cancel) = self
                    .start_backend_and_wait_ready(
                        root,
                        settings,
                        driver.as_ref(),
                        app_id,
                        &sandbox_dir,
                        &manifest,
                    )
                    .await?;
                let _cancel_guard = self.register_in_flight_cancel(app_id, cancel.clone());
                let Some(port) = handle.port else {
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err("web app launched without an allocated loopback port".into());
                };
                if let Err(err) = self
                    .gateway
                    .set_route(app_id, UpstreamTarget::HttpBackend { port })
                {
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err(err);
                }

                let updated = {
                    let mut apps = self
                        .apps
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if cancel.is_cancelled() || self.is_shutting_down() || self.is_deleting(app_id)
                    {
                        false
                    } else if let Some(entry) = apps.get_mut(app_id) {
                        if entry.generation == generation {
                            let backend_watch_stop = CancellationToken::new();
                            let watch_task = self.spawn_backend_watcher(
                                app_id.to_string(),
                                generation,
                                Arc::clone(&driver),
                                handle.id.clone(),
                                backend_watch_stop.clone(),
                            );
                            entry.serve_mode = ServeMode::DevServer;
                            entry.driver = Some(Arc::clone(&driver));
                            entry.handle_id = Some(handle.id.clone());
                            entry.root_pid = handle.root_pid;
                            entry.backend_watch_stop = backend_watch_stop;
                            entry.backend_watch_task = Some(watch_task);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };

                if !updated {
                    self.gateway.remove_route(app_id);
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err("app state changed while upgrading to dev_server".into());
                }
                Ok((ServeMode::DevServer, true))
            }
            _ => {
                let has_static = manifest
                    .build
                    .as_ref()
                    .and_then(|b| b.static_dist_trimmed())
                    .is_some_and(|dist| resolve_safe_static_dist(&sandbox_dir, dist).is_ok());
                Ok((
                    if has_static {
                        ServeMode::StaticDist
                    } else {
                        ServeMode::DevServer
                    },
                    false,
                ))
            }
        }
    }

    async fn start_backend_and_wait_ready(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        driver: &dyn SandboxDriver,
        app_id: &str,
        sandbox_dir: &Path,
        manifest: &FictilManifest,
    ) -> Result<(RunningSandboxHandle, CancellationToken), String> {
        // Enforce protected env-key rules, Red denials, Yellow approval matching,
        // and workspace cwd containment before launching.
        for (idx, step) in manifest.setup.iter().enumerate() {
            for key in step.env.keys() {
                if is_protected_manifest_env_key(key) {
                    return Err(format!(
                        "manifest setup[{idx}].env must not set protected environment variable {key:?}"
                    ));
                }
            }
        }
        for key in manifest.start.env.keys() {
            if is_protected_manifest_env_key(key) {
                return Err(format!(
                    "manifest start.env must not set protected environment variable {key:?}"
                ));
            }
        }
        let policy = ToolPolicyGate::new(
            sandbox_dir.to_path_buf(),
            app_id.to_string(),
            Arc::new(DenyAllPrompter),
        );
        let start_cwd_rel = manifest.start.cwd.as_deref().unwrap_or(".");
        let start_cwd = policy
            .check_read_path(start_cwd_rel)
            .map_err(|e| format!("invalid start.cwd: {e}"))?;
        let trusted_stem = resolve_trusted_runtime_stem(root, sandbox_dir, &manifest.start.cmd);
        let workspace_binary = resolve_workspace_executable(sandbox_dir, &manifest.start.cmd);
        let allows_workspace_exe = workspace_binary.is_some()
            && (manifest.app_mode == AppMode::PrebuiltExe
                || manifest
                    .build
                    .as_ref()
                    .and_then(|b| b.output_binary_trimmed())
                    .is_some());
        let classify_cmd = trusted_stem
            .as_deref()
            .unwrap_or(manifest.start.cmd.as_str());
        match policy.classify_command(classify_cmd, &manifest.start.args) {
            PolicyDecision::Allow => {}
            PolicyDecision::Deny { reason } => {
                return Err(format!("launch command denied by policy: {reason}"));
            }
            PolicyDecision::RequireApproval(req) => {
                let exempt_safe_start = req.action_kind == "command_exec"
                    && (allows_workspace_exe
                        || trusted_stem.as_deref().is_some_and(|stem| {
                            is_safe_manifest_start_command(
                                &policy,
                                stem,
                                start_cwd_rel,
                                &manifest.start.args,
                            )
                        }));
                if !exempt_safe_start && !matches_approved_start(sandbox_dir, manifest) {
                    return Err("manifest start command requires re-approval".into());
                }
            }
        }

        let extra_env = self.load_app_extra_env(root, settings, app_id)?;
        let redactor = self.build_redactor_for_app(root, app_id);
        let logs_dir = root
            .try_app_logs_dir(app_id)
            .map_err(|e| format!("invalid app logs dir: {e}"))?;
        fs::create_dir_all(&logs_dir)
            .map_err(|e| format!("failed to create app logs dir: {e}"))?;
        ensure_plain_userdata_dirs(&policy, &manifest.userdata_paths)
            .map_err(|e| e.to_string())?;
        let app_log_path = logs_dir.join("app.log");

        let launch_env = merge_command_env(&manifest.start.env, &extra_env);
        let allocate_port =
            manifest.kind == AppKind::Web || manifest_uses_port_placeholder(manifest);
        let launch_program = workspace_binary.unwrap_or_else(|| PathBuf::from(&manifest.start.cmd));
        let launch_spec = LaunchSpec {
            program: launch_program,
            args: manifest.start.args.clone(),
            cwd: start_cwd,
            env: launch_env,
            hide_window: matches!(manifest.kind, AppKind::Web | AppKind::Service),
            allocate_port,
            log_file: Some(app_log_path.clone()),
        };
        let sandbox_ctx = SandboxContext {
            app_id: app_id.to_string(),
            sandbox_dir: sandbox_dir.to_path_buf(),
            manifest: manifest.clone(),
            settings: settings.clone(),
            extra_env,
        };

        let handle = driver
            .launch_app(&sandbox_ctx, &launch_spec)
            .await
            .map_err(|e| redactor.redact(&format!("failed to launch app: {e}")))?;

        let cancel = self.shutdown_token.child_token();
        let _cancel_guard = self.register_in_flight_cancel(app_id, cancel.clone());
        if cancel.is_cancelled() || self.is_shutting_down() || self.is_deleting(app_id) {
            let _ = driver.terminate_tree(&handle.id).await;
            return Err("launch cancelled".into());
        }

        let readiness_res = match &manifest.readiness {
            ReadinessSpec::Http { url, timeout_sec } => {
                let resolved_url = match resolve_readiness_url(url, handle.port) {
                    Ok(u) => u,
                    Err(err) => {
                        let _ = driver.terminate_tree(&handle.id).await;
                        return Err(err);
                    }
                };
                let dur = Duration::from_secs((*timeout_sec).max(1) as u64);
                wait_for_http_ready_with_exit_check(driver, &handle.id, &resolved_url, dur, &cancel)
                    .await
            }
            ReadinessSpec::Window { timeout_sec } => {
                let dur = Duration::from_secs((*timeout_sec).max(1) as u64);
                wait_for_visible_window(driver, &handle.id, dur, &cancel)
                    .await
                    .map_err(|e| e.to_string())
            }
        };

        if let Err(err) = readiness_res {
            let _ = driver.terminate_tree(&handle.id).await;
            let scrubbed_err = redact_error_with_byok(&redactor, &err);
            let tail = read_log_lines_redacted(sandbox_dir, &app_log_path, &redactor, 40).join("\n");
            let msg = if tail.is_empty() {
                format!("app readiness failed: {scrubbed_err}")
            } else {
                format!("app readiness failed: {scrubbed_err}\n{tail}")
            };
            return Err(msg);
        }

        if cancel.is_cancelled() || self.is_shutting_down() || self.is_deleting(app_id) {
            let _ = driver.terminate_tree(&handle.id).await;
            return Err("launch cancelled".into());
        }

        Ok((handle, cancel))
    }

    /// Launches a multi-service application graph (`manifest.services[]` + `manifest.routes[]`)
    /// in topological dependency order, injects `FICTIL_SERVICE_<NAME>_PORT` / `_URL` into
    /// downstream services, waits for each service's readiness check, and constructs the
    /// `UpstreamTarget::MultiRoute` gateway table.
    #[allow(clippy::type_complexity)]
    async fn start_multi_service_and_wait_ready(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        driver: &dyn SandboxDriver,
        app_id: &str,
        sandbox_dir: &Path,
        manifest: &FictilManifest,
    ) -> Result<
        (
            RunningSandboxHandle,
            Vec<(String, SandboxHandleId)>,
            UpstreamTarget,
            Vec<u16>,
            CancellationToken,
        ),
        String,
    > {
        let ordered = topo_sort_services(&manifest.services)?;
        let policy = ToolPolicyGate::new(
            sandbox_dir.to_path_buf(),
            app_id.to_string(),
            Arc::new(DenyAllPrompter),
        );
        let base_extra_env = self.load_app_extra_env(root, settings, app_id)?;
        let redactor = self.build_redactor_for_app(root, app_id);
        let logs_dir = root
            .try_app_logs_dir(app_id)
            .map_err(|e| format!("invalid app logs dir: {e}"))?;
        fs::create_dir_all(&logs_dir)
            .map_err(|e| format!("failed to create app logs dir: {e}"))?;
        ensure_plain_userdata_dirs(&policy, &manifest.userdata_paths)
            .map_err(|e| e.to_string())?;

        let cancel = self.shutdown_token.child_token();
        let _cancel_guard = self.register_in_flight_cancel(app_id, cancel.clone());

        let mut started: Vec<(String, RunningSandboxHandle)> = Vec::new();
        let mut service_ports: HashMap<String, u16> = HashMap::new();
        let mut propagated_env: HashMap<String, String> = HashMap::new();

        for svc in ordered {
            for key in svc.env.keys() {
                if is_protected_manifest_env_key(key) {
                    cleanup_started_services(driver, &started).await;
                    return Err(format!(
                        "service '{}' env must not set protected key {key:?}",
                        svc.name
                    ));
                }
            }
            let cwd_rel = svc.cwd.as_deref().unwrap_or(".");
            let svc_cwd = match policy.check_read_path(cwd_rel) {
                Ok(p) => p,
                Err(e) => {
                    cleanup_started_services(driver, &started).await;
                    return Err(format!("invalid cwd for service '{}': {e}", svc.name));
                }
            };
            let trusted_stem = resolve_trusted_runtime_stem(root, sandbox_dir, &svc.cmd);
            let workspace_binary = resolve_workspace_executable(sandbox_dir, &svc.cmd);
            let classify_cmd = trusted_stem.as_deref().unwrap_or(svc.cmd.as_str());
            match policy.classify_command(classify_cmd, &svc.args) {
                PolicyDecision::Allow => {}
                PolicyDecision::Deny { reason } => {
                    cleanup_started_services(driver, &started).await;
                    return Err(format!(
                        "service '{}' command denied by policy: {reason}",
                        svc.name
                    ));
                }
                PolicyDecision::RequireApproval(req) => {
                    let safe_ws_bin = req.action_kind == "command_exec" && workspace_binary.is_some();
                    let safe_runtime = req.action_kind == "command_exec"
                        && trusted_stem.as_deref().is_some_and(|stem| {
                            is_safe_manifest_start_command(&policy, stem, cwd_rel, &svc.args)
                        });
                    if !safe_ws_bin && !safe_runtime && !matches_approved_start(sandbox_dir, manifest)
                    {
                        cleanup_started_services(driver, &started).await;
                        return Err(format!(
                            "service '{}' command requires approval: {}",
                            svc.name, req.raw_command
                        ));
                    }
                }
            }

            let mut merged_extra = base_extra_env.clone();
            merged_extra.extend(propagated_env.clone());
            let launch_env = merge_command_env(&svc.env, &merged_extra);
            let svc_log_path = logs_dir.join(format!("service-{}.log", svc.name));
            let launch_program = workspace_binary.unwrap_or_else(|| PathBuf::from(&svc.cmd));

            let sandbox_ctx = SandboxContext {
                app_id: app_id.to_string(),
                sandbox_dir: sandbox_dir.to_path_buf(),
                manifest: manifest.clone(),
                settings: settings.clone(),
                extra_env: merged_extra,
            };

            let handle = match driver
                .launch_app(
                    &sandbox_ctx,
                    &LaunchSpec {
                        program: launch_program,
                        args: svc.args.clone(),
                        cwd: svc_cwd,
                        env: launch_env,
                        hide_window: true,
                        allocate_port: true,
                        log_file: Some(svc_log_path.clone()),
                    },
                )
                .await
            {
                Ok(h) => h,
                Err(e) => {
                    cleanup_started_services(driver, &started).await;
                    return Err(redactor.redact(&format!(
                        "failed to launch service '{}': {e}",
                        svc.name
                    )));
                }
            };

            if cancel.is_cancelled() || self.is_shutting_down() || self.is_deleting(app_id) {
                let _ = driver.terminate_tree(&handle.id).await;
                cleanup_started_services(driver, &started).await;
                return Err("launch cancelled".into());
            }

            if let Some(ReadinessSpec::Http { url, timeout_sec }) = &svc.readiness {
                let resolved_url = match resolve_readiness_url(url, handle.port) {
                    Ok(u) => u,
                    Err(e) => {
                        let _ = driver.terminate_tree(&handle.id).await;
                        cleanup_started_services(driver, &started).await;
                        return Err(e);
                    }
                };
                let dur = Duration::from_secs((*timeout_sec).max(1) as u64);
                if let Err(err) =
                    wait_for_http_ready_with_exit_check(driver, &handle.id, &resolved_url, dur, &cancel)
                        .await
                {
                    let _ = driver.terminate_tree(&handle.id).await;
                    cleanup_started_services(driver, &started).await;
                    let scrubbed = redact_error_with_byok(&redactor, &err);
                    let tail =
                        read_log_lines_redacted(sandbox_dir, &svc_log_path, &redactor, 30)
                            .join("\n");
                    return Err(if tail.is_empty() {
                        format!("service '{}' readiness failed: {scrubbed}", svc.name)
                    } else {
                        format!("service '{}' readiness failed: {scrubbed}\n{tail}", svc.name)
                    });
                }
            }

            if let Some(port) = handle.port {
                let svc_key = svc.name.trim().to_ascii_lowercase();
                service_ports.insert(svc_key, port);
                let env_slug: String = svc
                    .name
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' })
                    .collect();
                propagated_env.insert(format!("FICTIL_SERVICE_{env_slug}_PORT"), port.to_string());
                propagated_env.insert(
                    format!("FICTIL_SERVICE_{env_slug}_URL"),
                    format!("http://127.0.0.1:{port}"),
                );
            }
            started.push((svc.name.clone(), handle));
        }

        let mut rules = Vec::new();
        if manifest.routes.is_empty() {
            if let Some((_, first_handle)) = started.first() {
                if let Some(port) = first_handle.port {
                    rules.push(PrefixRoute {
                        path_prefix: "/".into(),
                        target: RouteTarget::HttpBackend { port },
                        strip_prefix: false,
                    });
                }
            }
        } else {
            for route in &manifest.routes {
                if let Some(svc_name) = route.service.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let Some(&port) = service_ports.get(&svc_name.to_ascii_lowercase()) else {
                        cleanup_started_services(driver, &started).await;
                        return Err(format!(
                            "route '{}' references service '{}' without an allocated port",
                            route.path_prefix, svc_name
                        ));
                    };
                    rules.push(PrefixRoute {
                        path_prefix: route.path_prefix.clone(),
                        target: RouteTarget::HttpBackend { port },
                        strip_prefix: route.strip_prefix,
                    });
                } else if let Some(static_dist) =
                    route.static_dist.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    let dist_dir = match resolve_safe_static_dist(sandbox_dir, static_dist) {
                        Ok(dir) => dir,
                        Err(e) => {
                            cleanup_started_services(driver, &started).await;
                            return Err(e);
                        }
                    };
                    rules.push(PrefixRoute {
                        path_prefix: route.path_prefix.clone(),
                        target: RouteTarget::StaticDir { path: dist_dir },
                        strip_prefix: route.strip_prefix,
                    });
                }
            }
        }

        let all_ports: Vec<u16> = started.iter().filter_map(|(_, h)| h.port).collect();
        let mut iter = started.into_iter();
        let Some((_, primary)) = iter.next() else {
            return Err("manifest.services must not be empty".into());
        };
        let extra_handles: Vec<(String, SandboxHandleId)> =
            iter.map(|(name, h)| (name, h.id)).collect();

        Ok((
            primary,
            extra_handles,
            UpstreamTarget::MultiRoute { rules },
            all_ports,
            cancel,
        ))
    }

    /// Detaches and terminates ONLY the standalone WebView2 runner window for `app_id`,
    /// preserving any running backend process (Job Object) and gateway route so the app
    /// can transition seamlessly into Desktop Widget mode without cold-restarting.
    pub async fn detach_standalone_window(&self, app_id: &str, window_hub: &WindowHub) -> bool {
        let launch_lock = self.app_launch_lock(app_id);
        let _guard = launch_lock.lock().await;

        let detached = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(entry) = apps.get_mut(app_id) {
                if entry.runner_pid.is_some() {
                    entry.runner_pid = None;
                    let stop = entry.runner_stop.take();
                    let task = entry.runner_task.take();
                    Some((stop, task))
                } else {
                    None
                }
            } else {
                None
            }
        };

        let Some((stop_tok, task)) = detached else {
            return false;
        };
        if let Some(tok) = stop_tok {
            tok.cancel();
        }
        if let Some(task) = task {
            let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
        }
        window_hub.remove_control(app_id);
        true
    }

    pub async fn stop_app(&self, app_id: &str) -> Result<(), String> {
        // Cancel any in-flight readiness wait first so acquiring `launch_lock` is immediate.
        self.cancel_in_flight_launch(app_id);
        let launch_lock = self.app_launch_lock(app_id);
        let _guard = launch_lock.lock().await;
        self.stop_app_locked(app_id).await
    }

    pub async fn stop_app_locked(&self, app_id: &str) -> Result<(), String> {
        let entry = self
            .apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(app_id);
        self.gateway.remove_route(app_id);

        let Some(entry) = entry else {
            return Ok(());
        };
        let driver = entry.driver.clone().or_else(|| self.default_driver());
        if let Some(driver) = driver {
            cleanup_entry(driver.as_ref(), entry).await;
        } else {
            stop_entry_tasks_only(entry).await;
        }
        Ok(())
    }

    pub async fn shutdown_all(&self) {
        self.begin_shutdown();
        let entries: Vec<ManagedAppEntry> = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            apps.drain().map(|(_, entry)| entry).collect()
        };
        let token_apps: Vec<String> = self
            .byok_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain()
            .map(|(app_id, _)| app_id)
            .collect();

        for app_id in token_apps {
            self.gateway.revoke_byok_token(&app_id);
        }

        let fallback_driver = self.default_driver();
        for entry in entries {
            self.gateway.remove_route(&entry.app_id);
            self.gateway.revoke_byok_token(&entry.app_id);
            let drv = entry.driver.clone().or_else(|| fallback_driver.clone());
            if let Some(ref drv) = drv {
                cleanup_entry(drv.as_ref(), entry).await;
            } else {
                stop_entry_tasks_only(entry).await;
            }
        }
    }

    fn spawn_runner_window(
        self: &Arc<Self>,
        app_id: &str,
        generation: u64,
        manifest: &FictilManifest,
        sandbox_dir: &Path,
        origin_url: &str,
        settings: &Settings,
    ) -> Result<(u32, CancellationToken, JoinHandle<()>), String> {
        let runner_exe = std::env::current_exe()
            .map_err(|e| format!("failed to locate fictild executable: {e}"))?
            .with_file_name("fictil-runner.exe");
        if !runner_exe.is_file() {
            return Err(format!(
                "fictil-runner.exe not found next to fictild ({})",
                runner_exe.display()
            ));
        }
        let user_data_dir = webview2_user_data_dir(sandbox_dir);
        fs::create_dir_all(&user_data_dir)
            .map_err(|e| format!("failed to create webview data dir: {e}"))?;

        let icon_ico = sandbox_dir.join(".fictil").join("icon.ico");
        if fs::symlink_metadata(&icon_ico).is_err() {
            let _ = fictil_host::ensure_app_icon(sandbox_dir, app_id, &manifest.name, None);
        }

        let title = if manifest.window.title.trim().is_empty() {
            &manifest.name
        } else {
            &manifest.window.title
        };
        let border = BorderStyle::new(settings.border_visible, settings.border_width_px);
        let initial_net_policy = read_effective_runner_policy_from_sandbox(sandbox_dir, manifest);
        let pac_url = self.gateway.app_pac_url(app_id);
        let args = build_web_runner_args(
            app_id,
            title,
            origin_url,
            &user_data_dir,
            &pac_url,
            manifest.window.width,
            manifest.window.height,
            &self.daemon_pipe,
            border,
            settings.download_dir.as_deref(),
            sandbox_dir,
            initial_net_policy.as_ref(),
        );

        let mut cmd = Command::new(&runner_exe);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn fictil-runner.exe: {e}"))?;
        let pid = child
            .id()
            .ok_or_else(|| "spawned fictil-runner.exe exited immediately".to_string())?;

        let stop_token = CancellationToken::new();
        let watch_stop = stop_token.clone();
        let supervisor = Arc::clone(self);
        let owned_app_id = app_id.to_string();

        let task = tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = watch_stop.cancelled() => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
                _ = child.wait() => {
                    supervisor.on_runner_exited(&owned_app_id, generation).await;
                }
            }
        });

        Ok((pid, stop_token, task))
    }

    fn spawn_overlay_runner(
        self: &Arc<Self>,
        app_id: &str,
        generation: u64,
        target_hwnd: usize,
        settings: &Settings,
    ) -> Result<(u32, CancellationToken, JoinHandle<()>), String> {
        let runner_exe = std::env::current_exe()
            .map_err(|e| format!("failed to locate fictild executable: {e}"))?
            .with_file_name("fictil-runner.exe");
        if !runner_exe.is_file() {
            return Err(format!(
                "fictil-runner.exe not found next to fictild ({})",
                runner_exe.display()
            ));
        }
        let border = BorderStyle::new(settings.border_visible, settings.border_width_px);
        let border_width = border.width_px.to_string();
        let border_visible = if border.visible { "true" } else { "false" };
        let target_hwnd_str = target_hwnd.to_string();

        let mut cmd = Command::new(&runner_exe);
        cmd.args([
            "--mode",
            "overlay",
            "--app-id",
            app_id,
            "--target-hwnd",
            &target_hwnd_str,
            "--pipe",
            &self.daemon_pipe,
            "--border-width",
            &border_width,
            "--border-visible",
            border_visible,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn overlay fictil-runner.exe: {e}"))?;
        let pid = child
            .id()
            .ok_or_else(|| "spawned overlay fictil-runner.exe exited immediately".to_string())?;

        let stop_token = CancellationToken::new();
        let watch_stop = stop_token.clone();
        let supervisor = Arc::clone(self);
        let owned_app_id = app_id.to_string();

        let task = tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = watch_stop.cancelled() => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
                _ = child.wait() => {
                    supervisor.on_overlay_exited(&owned_app_id, generation);
                }
            }
        });

        Ok((pid, stop_token, task))
    }

    fn on_overlay_exited(&self, app_id: &str, generation: u64) {
        let mut apps = self
            .apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = apps.get_mut(app_id) {
            if existing.generation == generation {
                existing.overlay_pid = None;
                existing.overlay_stop = None;
                existing.overlay_task = None;
            }
        }
    }

    async fn on_runner_exited(&self, app_id: &str, generation: u64) {
        let entry = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match apps.get(app_id) {
                Some(existing) if existing.generation == generation => apps.remove(app_id),
                _ => None,
            }
        };
        let Some(mut entry) = entry else {
            return;
        };
        // Detach our own JoinHandle so cleanup doesn't self-await.
        entry.runner_task.take();
        entry.runner_stop.take();
        self.gateway.remove_route(app_id);
        let driver = entry.driver.clone().or_else(|| self.default_driver());
        if let Some(driver) = driver {
            cleanup_entry(driver.as_ref(), entry).await;
        } else {
            stop_entry_tasks_only(entry).await;
        }
    }

    fn spawn_backend_watcher(
        self: &Arc<Self>,
        app_id: String,
        generation: u64,
        driver: Arc<dyn SandboxDriver>,
        handle_id: SandboxHandleId,
        stop: CancellationToken,
    ) -> JoinHandle<()> {
        let supervisor = Arc::clone(self);
        let handle_id_for_check = handle_id.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(EXIT_WATCH_POLL_INTERVAL);
            loop {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => break,
                    _ = interval.tick() => {
                        match driver.list_pids(&handle_id).await {
                            Ok(pids) if !pids.is_empty() => continue,
                            Ok(_) | Err(SandboxError::NotFound(_)) => {
                                supervisor
                                    .on_backend_exited(
                                        &app_id,
                                        generation,
                                        &handle_id_for_check,
                                        driver.as_ref(),
                                    )
                                    .await;
                                break;
                            }
                            Err(_) => continue,
                        }
                    }
                }
            }
        })
    }

    async fn on_backend_exited(
        &self,
        app_id: &str,
        generation: u64,
        handle_id: &SandboxHandleId,
        driver: &dyn SandboxDriver,
    ) {
        let entry = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match apps.get(app_id) {
                Some(existing)
                    if existing.generation == generation
                        && existing.handle_id.as_ref() == Some(handle_id) =>
                {
                    apps.remove(app_id)
                }
                _ => None,
            }
        };
        let Some(mut entry) = entry else {
            return;
        };
        // Detach our own JoinHandle so cleanup doesn't self-await.
        entry.backend_watch_task.take();
        self.gateway.remove_route(app_id);
        cleanup_entry(driver, entry).await;
    }
}

async fn cleanup_entry(driver: &dyn SandboxDriver, mut entry: ManagedAppEntry) {
    entry.backend_watch_stop.cancel();
    if let Some(stop_runner) = entry.runner_stop.take() {
        stop_runner.cancel();
    }
    if let Some(stop_overlay) = entry.overlay_stop.take() {
        stop_overlay.cancel();
    }
    let graceful_timeout = entry.graceful_close_timeout;
    for (_, extra_hid) in entry.extra_handles.drain(..).rev() {
        let _ = driver.graceful_stop(&extra_hid, graceful_timeout).await;
    }
    if let Some(handle_id) = entry.handle_id.take() {
        let _ = driver.graceful_stop(&handle_id, graceful_timeout).await;
    }
    if let Some(task) = entry.runner_task.take() {
        let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
    }
    if let Some(task) = entry.overlay_task.take() {
        let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
    }
    if let Some(task) = entry.backend_watch_task.take() {
        task.abort();
        let _ = task.await;
    }
}

async fn terminate_handle_group(
    driver: &dyn SandboxDriver,
    primary: &SandboxHandleId,
    extras: &[(String, SandboxHandleId)],
) {
    for (_, hid) in extras.iter().rev() {
        let _ = driver.terminate_tree(hid).await;
    }
    let _ = driver.terminate_tree(primary).await;
}

async fn cleanup_started_services(
    driver: &dyn SandboxDriver,
    started: &[(String, RunningSandboxHandle)],
) {
    for (_, h) in started.iter().rev() {
        let _ = driver.terminate_tree(&h.id).await;
    }
}

fn default_graceful_timeout(kind: AppKind, shutdown_sec: Option<u32>) -> Duration {
    if let Some(secs) = shutdown_sec {
        return Duration::from_secs(secs.min(30) as u64);
    }
    match kind {
        AppKind::NativeGui | AppKind::Cli => Duration::from_secs(5),
        AppKind::Web | AppKind::Service => Duration::from_secs(2),
    }
}

fn manifest_graceful_timeout(manifest: &FictilManifest) -> Duration {
    default_graceful_timeout(
        manifest.kind,
        manifest.shutdown.as_ref().map(|s| s.graceful_close_timeout_sec),
    )
}

fn resolve_workspace_executable(sandbox_dir: &Path, raw_cmd: &str) -> Option<PathBuf> {
    let trimmed = raw_cmd.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.contains(':')
    {
        return None;
    }
    let rel = trimmed
        .strip_prefix("./")
        .or_else(|| trimmed.strip_prefix(".\\"))
        .unwrap_or(trimmed);
    let candidate = sandbox_dir.join("workspace").join(rel);
    if is_safe_file_within(&sandbox_dir.join("workspace"), &candidate)
        && is_safe_file_within(sandbox_dir, &candidate)
    {
        Some(candidate)
    } else {
        None
    }
}

fn topo_sort_services(services: &[ServiceSpec]) -> Result<Vec<&ServiceSpec>, String> {
    let mut by_key: HashMap<String, &ServiceSpec> = HashMap::new();
    for svc in services {
        by_key.insert(svc.name.trim().to_ascii_lowercase(), svc);
    }
    let mut visited = HashSet::<String>::new();
    let mut visiting = HashSet::<String>::new();
    let mut order = Vec::<&ServiceSpec>::with_capacity(services.len());

    fn visit<'a>(
        key: &str,
        by_key: &HashMap<String, &'a ServiceSpec>,
        visited: &mut HashSet<String>,
        visiting: &mut HashSet<String>,
        order: &mut Vec<&'a ServiceSpec>,
    ) -> Result<(), String> {
        if visited.contains(key) {
            return Ok(());
        }
        if !visiting.insert(key.to_string()) {
            return Err(format!("cyclic service dependency involving '{key}'"));
        }
        let Some(svc) = by_key.get(key) else {
            return Err(format!("unknown service dependency '{key}'"));
        };
        for dep in &svc.depends_on {
            let dep_key = dep.trim().to_ascii_lowercase();
            visit(&dep_key, by_key, visited, visiting, order)?;
        }
        visiting.remove(key);
        visited.insert(key.to_string());
        order.push(svc);
        Ok(())
    }

    for svc in services {
        let key = svc.name.trim().to_ascii_lowercase();
        visit(&key, &by_key, &mut visited, &mut visiting, &mut order)?;
    }
    Ok(order)
}

async fn stop_entry_tasks_only(mut entry: ManagedAppEntry) {
    entry.backend_watch_stop.cancel();
    if let Some(stop_runner) = entry.runner_stop.take() {
        stop_runner.cancel();
    }
    if let Some(stop_overlay) = entry.overlay_stop.take() {
        stop_overlay.cancel();
    }
    if let Some(task) = entry.runner_task.take() {
        let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
    }
    if let Some(task) = entry.overlay_task.take() {
        let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
    }
    if let Some(task) = entry.backend_watch_task.take() {
        task.abort();
        let _ = task.await;
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_web_runner_args(
    app_id: &str,
    title: &str,
    origin_url: &str,
    user_data_dir: &Path,
    pac_url: &str,
    width: u32,
    height: u32,
    daemon_pipe: &str,
    border: BorderStyle,
    download_dir: Option<&str>,
    sandbox_dir: &Path,
    network_policy: Option<&RunnerNetworkPolicy>,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec![
        "--mode".into(),
        "web".into(),
        "--app-id".into(),
        app_id.into(),
        "--title".into(),
        title.into(),
        "--url".into(),
        origin_url.into(),
        "--user-data-dir".into(),
        user_data_dir.as_os_str().to_os_string(),
        "--pac-url".into(),
        pac_url.into(),
        "--width".into(),
        width.max(320).to_string().into(),
        "--height".into(),
        height.max(240).to_string().into(),
        "--pipe".into(),
        daemon_pipe.into(),
        "--border-width".into(),
        border.width_px.to_string().into(),
        "--border-visible".into(),
        if border.visible { "true" } else { "false" }.into(),
    ];
    if let Some(dir) = download_dir.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--download-dir".into());
        args.push(dir.into());
    }
    if let Some(policy) = network_policy {
        if let Ok(encoded) = serde_json::to_string(policy) {
            args.push("--network-policy-json".into());
            args.push(encoded.into());
        }
    }
    let icon_path = sandbox_dir.join(".fictil").join("icon.ico");
    if is_safe_file_within(sandbox_dir, &icon_path) {
        args.push("--icon".into());
        args.push(icon_path.into_os_string());
    }
    args
}

fn wants_appcontainer_loopback(
    root: &FictilRoot,
    app_id: &str,
    manifest: &FictilManifest,
) -> bool {
    if !matches!(manifest.kind, AppKind::Web | AppKind::Service) {
        return false;
    }
    let local_perms = root
        .try_app_local_state_path(app_id)
        .ok()
        .and_then(|p| AppLocalState::load_or_default(&p).ok())
        .and_then(|s| s.permissions_override);
    let desired = local_perms
        .as_ref()
        .or(manifest.declared_permissions.as_ref())
        .map(|p| p.isolation_level)
        .unwrap_or(IsolationLevel::UserlandCompat);
    desired == IsolationLevel::AppContainer
}

fn read_effective_runner_policy(
    root: &FictilRoot,
    app_id: &str,
    manifest: &FictilManifest,
) -> Option<RunnerNetworkPolicy> {
    let sandbox_dir = root.try_sandbox_dir(app_id).ok()?;
    read_effective_runner_policy_from_sandbox(&sandbox_dir, manifest)
}

fn read_effective_runner_policy_from_sandbox(
    sandbox_dir: &Path,
    manifest: &FictilManifest,
) -> Option<RunnerNetworkPolicy> {
    let local_path = sandbox_dir.join(".fictil").join("local-state.json");
    let local_perms = AppLocalState::load_or_default(&local_path)
        .ok()
        .and_then(|s| s.permissions_override);
    let effective = local_perms.or_else(|| manifest.declared_permissions.clone())?;
    Some(RunnerNetworkPolicy {
        policy: effective.network_policy,
        allowed_domains: effective.allowed_domains,
        session_allowed_domains: Vec::new(),
        blocked_domains: Vec::new(),
    })
}

fn manifest_uses_port_placeholder(manifest: &FictilManifest) -> bool {
    if manifest.start.args.iter().any(|a| a.contains("{{PORT}}")) {
        return true;
    }
    if manifest.start.env.values().any(|v| v.contains("{{PORT}}")) {
        return true;
    }
    matches!(&manifest.readiness, ReadinessSpec::Http { url, .. } if url.contains("{{PORT}}"))
}

fn resolve_readiness_url(template: &str, allocated_port: Option<u16>) -> Result<String, String> {
    if template.contains("{{PORT}}") {
        let Some(port) = allocated_port else {
            return Err(format!(
                "readiness URL {template:?} references {{{{PORT}}}} but no loopback port was allocated"
            ));
        };
        Ok(template.replace("{{PORT}}", &port.to_string()))
    } else {
        Ok(template.to_string())
    }
}

async fn wait_for_http_ready_with_exit_check(
    driver: &dyn SandboxDriver,
    handle_id: &SandboxHandleId,
    url: &str,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let probe = PortBroker::wait_http_ready(url, timeout);
    let exit_watcher = async {
        loop {
            match driver.list_pids(handle_id).await {
                Ok(pids) if pids.is_empty() => return,
                Err(SandboxError::NotFound(_)) => return,
                _ => {}
            }
            tokio::time::sleep(READINESS_EXIT_POLL_INTERVAL).await;
        }
    };

    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err("launch cancelled".into()),
        _ = exit_watcher => Err(format!(
            "sandbox process exited before HTTP endpoint became ready at {url}"
        )),
        res = probe => res.map_err(|e| format!("HTTP readiness failed: {e}")),
    }
}

#[cfg(windows)]
pub(super) fn focus_visible_window_for_pids(pids: &[u32]) -> bool {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        SetForegroundWindow, ShowWindowAsync, SW_RESTORE,
    };

    if pids.is_empty() {
        return false;
    }

    struct SearchState<'a> {
        pids: &'a [u32],
        found: Option<HWND>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to the live stack-allocated `SearchState` passed into `EnumWindows`.
        let state = &mut *(lparam.0 as *mut SearchState<'_>);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut window_pid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut window_pid));
        if window_pid == 0 || !state.pids.contains(&window_pid) {
            return BOOL(1);
        }
        let mut class_buf = [0u16; 64];
        let class_len = GetClassNameW(hwnd, &mut class_buf);
        if class_len > 0 {
            let class_name = String::from_utf16_lossy(&class_buf[..class_len as usize]);
            if class_name.eq_ignore_ascii_case("ConsoleWindowClass") {
                return BOOL(1);
            }
        }
        state.found = Some(hwnd);
        BOOL(0)
    }

    let mut state = SearchState { pids, found: None };
    // SAFETY: `state` outlives `EnumWindows`, which invokes `enum_proc` synchronously on this thread.
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM((&mut state as *mut SearchState<'_>) as isize),
        );
        if let Some(hwnd) = state.found {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
            return true;
        }
    }
    false
}

#[cfg(not(windows))]
pub(super) fn focus_visible_window_for_pids(_pids: &[u32]) -> bool {
    false
}
