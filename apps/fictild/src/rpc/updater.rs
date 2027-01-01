use crate::daemon::{DaemonHandler, InFlightGuard, InstallGuard, SHUTDOWN_FLUSH_DELAY};
use crate::rpc::{optional_bool, require_context, require_context_mut, settings_file_path};
use crate::updater::UpdateCoordinatorError;
use fictil_core::{normalize_skipped_update_version, Settings};
use fictil_ipc::RpcError;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

impl DaemonHandler {
    pub(super) async fn handle_get_update_state(&self) -> Result<Value, RpcError> {
        let root = {
            let mut state = self.state.lock().await;
            state.touch_activity();
            state.context.as_ref().map(|ctx| ctx.root.clone())
        };
        let snap = self.updater.snapshot(root.as_ref());
        serde_json::to_value(snap)
            .map_err(|e| RpcError::internal(format!("failed to serialize update state: {e}")))
    }

    pub(super) async fn handle_check_for_updates(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let force = optional_bool(&params, "force")?.unwrap_or(false);
        let (root, settings) = {
            let mut state = self.state.lock().await;
            if self.update_installing.load(Ordering::SeqCst) {
                return Err(RpcError::invalid_request(
                    "an update installation is currently in progress",
                ));
            }
            state.touch_activity();
            match state.context.as_ref() {
                Some(ctx) => (Some(ctx.root.clone()), ctx.settings.clone()),
                None => (None, Settings::default()),
            }
        };
        let snap = self
            .updater
            .check_for_updates(root, settings, force)
            .await
            .map_err(update_err_to_rpc)?;
        self.touch_activity().await;
        serde_json::to_value(snap)
            .map_err(|e| RpcError::internal(format!("failed to serialize update state: {e}")))
    }

    pub(super) async fn handle_download_update(&self) -> Result<Value, RpcError> {
        let (root, settings) = {
            let mut state = self.state.lock().await;
            if self.update_installing.load(Ordering::SeqCst) {
                return Err(RpcError::invalid_request(
                    "an update installation is currently in progress",
                ));
            }
            state.touch_activity();
            let ctx = require_context(&state)?;
            (ctx.root.clone(), ctx.settings.clone())
        };
        let snap = self
            .updater
            .download_update(root, settings, Arc::clone(&self.disk_saver_gate))
            .await
            .map_err(update_err_to_rpc)?;
        self.touch_activity().await;
        serde_json::to_value(snap)
            .map_err(|e| RpcError::internal(format!("failed to serialize update state: {e}")))
    }

    pub(super) async fn handle_cancel_update_download(&self) -> Result<Value, RpcError> {
        self.touch_activity().await;
        let snap = self.updater.cancel_download();
        serde_json::to_value(snap)
            .map_err(|e| RpcError::internal(format!("failed to serialize update state: {e}")))
    }

    pub(super) async fn handle_install_downloaded_update(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let allow_stop_running_apps =
            optional_bool(&params, "allowStopRunningApps")?.unwrap_or(false);

        // Hard block #1: Disk Saver exclusive write lock (never bypassable).
        let _ds_read = self.disk_saver_gate.try_read().map_err(|_| {
            RpcError::invalid_request("Disk Saver cleanup is currently running; retry shortly")
        })?;

        let (root, registry, mut install_guard, _host_guard) = {
            let mut state = self.state.lock().await;
            if self.supervisor.is_shutting_down() {
                return Err(RpcError::invalid_request("daemon is shutting down"));
            }
            if self
                .update_installing
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return Err(RpcError::invalid_request(
                    "an update installation is already in progress",
                ));
            }
            let install_guard = InstallGuard {
                flag: &self.update_installing,
                keep_armed: false,
            };
            // Hard blocks #2-#6: active mutating/agent operations (never bypassable).
            if self.has_active_imports() {
                return Err(RpcError::invalid_request(
                    "cannot install update while a source import is active",
                ));
            }
            if self.jobs.has_active_jobs() {
                return Err(RpcError::invalid_request(
                    "cannot install update while an onboarding job is active",
                ));
            }
            if self.companion.has_active_activity() {
                return Err(RpcError::invalid_request(
                    "cannot install update while a Companion turn, rebuild, or maintenance operation is active",
                ));
            }
            if self.studio_assistant.has_active_turn() {
                return Err(RpcError::invalid_request(
                    "cannot install update while a Studio assistant turn is active",
                ));
            }
            if self
                .in_flight_host_ops
                .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return Err(RpcError::invalid_request(
                    "cannot install update while a host operation is active",
                ));
            }
            let guard = InFlightGuard {
                counter: Arc::clone(&self.in_flight_host_ops),
            };
            state.touch_activity();
            let ctx = require_context(&state)?;
            (
                ctx.root.clone(),
                Arc::clone(&ctx.registry),
                install_guard,
                guard,
            )
        };

        let record = self
            .updater
            .ready_download_record(&root)
            .map_err(update_err_to_rpc)?;

        let running_ids = self.supervisor.running_app_ids();
        if !running_ids.is_empty() && !allow_stop_running_apps {
            let names: Vec<String> = {
                let guard = registry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                running_ids
                    .iter()
                    .map(|id| {
                        guard
                            .get_app(id)
                            .ok()
                            .flatten()
                            .map(|r| r.name.trim().to_string())
                            .filter(|n| !n.is_empty())
                            .unwrap_or_else(|| id.clone())
                    })
                    .collect()
            };
            return Err(RpcError::invalid_request(format!(
                "RUNNING_APPS_CONFIRM_REQUIRED:{}:{}",
                names.len(),
                names.join(",")
            )));
        }

        let min_installer_bytes = self.updater.source_config().min_installer_bytes;
        let launch_root = root.clone();
        let launch_record = record.clone();
        let launch_res = tokio::task::spawn_blocking(move || {
            fictil_host::verify_and_launch_installer(
                &launch_root,
                &launch_record,
                min_installer_bytes,
            )
        })
        .await
        .map_err(|e| RpcError::internal(format!("installer launch task failed: {e}")))?;
        let launched_path = match launch_res {
            Ok(path) => path,
            Err(err) => {
                // Do NOT stop any running managed app if verification or CreateProcessW fails.
                // Re-verify on disk so tampered/corrupt installers revert ReadyToInstall -> Available.
                self.updater.reconcile_verified_on_disk(&root).await;
                return Err(RpcError::invalid_request(format!(
                    "failed to verify or launch installer: {err}"
                )));
            }
        };

        // Keep `update_installing` armed across the shutdown flush delay so no second
        // installer launch or mutating host op can sneak in before the daemon exits.
        install_guard.disarm();
        self.complete_update_install_shutdown().await;

        Ok(json!({
            "launched": true,
            "installerPath": launched_path.to_string_lossy(),
        }))
    }

    pub(crate) async fn complete_update_install_shutdown(&self) {
        // Stop running managed apps & widget host WITHOUT cancelling `self.shutdown` synchronously,
        // otherwise IpcServer breaks out of handle_connection before flushing the response.
        self.widget_host.shutdown().await;
        let running_ids = self.supervisor.running_app_ids();
        for id in running_ids {
            let _ = self.supervisor.stop_app(&id).await;
            self.window_hub.remove_control(&id);
        }
        let token = self.shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(SHUTDOWN_FLUSH_DELAY).await;
            token.cancel();
        });
    }

    pub(super) async fn handle_skip_update_version(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let raw_version = match params.get("version") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "field 'version' must be a string or null",
                ));
            }
        };
        let normalized = normalize_skipped_update_version(raw_version)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;

        let root = {
            let mut state = self.state.lock().await;
            if self.update_installing.load(Ordering::SeqCst) {
                return Err(RpcError::invalid_request(
                    "an update installation is currently in progress",
                ));
            }
            state.touch_activity();
            let ctx = require_context_mut(&mut state)?;
            let mut next = ctx.settings.clone();
            next.skipped_update_version = normalized;
            let settings_path = settings_file_path(&ctx.root);
            next.save(&settings_path)
                .map_err(|e| RpcError::internal(format!("failed to save settings.json: {e}")))?;
            ctx.settings = next.clone();
            *self
                .settings_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = next.clone();
            self.supervisor.update_settings(next.clone());
            self.updater.on_settings_updated(&next);
            let root = ctx.root.clone();
            state.touch_activity();
            root
        };

        let snap = self.updater.snapshot(Some(&root));
        serde_json::to_value(snap)
            .map_err(|e| RpcError::internal(format!("failed to serialize update state: {e}")))
    }

    pub(crate) fn ensure_auto_check_scheduler(self: &Arc<Self>) {
        if self
            .auto_check_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let handler = Arc::clone(self);
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            const INITIAL_DELAY: Duration = Duration::from_secs(8);
            const TICK_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);

            tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(INITIAL_DELAY) => {}
            }

            let mut ticker = tokio::time::interval(TICK_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                let ctx_opt = {
                    let state = handler.state.lock().await;
                    // CRITICAL: never call state.touch_activity() from the background scheduler
                    // so fictild's idle auto-exit timer keeps working when no clients/apps are active.
                    state
                        .context
                        .as_ref()
                        .map(|ctx| (ctx.root.clone(), ctx.settings.clone()))
                };
                let Some((root, settings)) = ctx_opt else {
                    continue;
                };
                if !handler.updater.should_auto_check(&settings) {
                    continue;
                }
                if shutdown.is_cancelled() || handler.supervisor.is_shutting_down() {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    _ = handler.updater.check_for_updates(Some(root), settings, false) => {}
                }
            }
        });
    }
}

fn update_err_to_rpc(err: UpdateCoordinatorError) -> RpcError {
    RpcError::invalid_request(err.into_message())
}
