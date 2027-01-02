use crate::daemon::{current_utc_rfc3339, DaemonHandler, InFlightGuard};
use crate::rpc::{
    optional_trimmed_str, read_manifest_if_present, require_context, required_non_empty_str,
    validate_and_normalize_app_id,
};
use fictil_agent::{
    export_fictil_package, import_source_with_options, inspect_fictil_package,
    save_approved_start, select_starter_for_prompt, touches_dependency_manifest, ImportSource,
    PromptSurfaceHint,
};
use fictil_core::{
    AppKind, AppPermissionsRecord, AppRecord, AppState, FictilManifest, IsolationLevel,
    NetworkPolicy,
};
use fictil_ipc::RpcError;
use fictil_sandbox::{resolve_proxy_env_overrides, RuntimeKind};
use fictil_snapshot::{SnapshotEngine, UpstreamSyncStatus};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

impl DaemonHandler {
    pub(super) async fn handle_export_fictil_package(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id_raw = params
            .get("app_id")
            .or_else(|| params.get("appId"))
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_params("app_id is required"))?;
        let app_id = validate_and_normalize_app_id(app_id_raw)?;
        let out_path_str = params
            .get("out_path")
            .or_else(|| params.get("outPath"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::invalid_params("out_path is required"))?
            .to_string();

        let (root, runtime_manager) = {
            let mut state = self.state.lock().await;
            state.touch_activity();
            let ctx = require_context(&state)?;
            (ctx.root.clone(), ctx.runtime_manager.clone())
        };
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let out_path = PathBuf::from(out_path_str);

        let report = tokio::task::spawn_blocking(move || {
            export_fictil_package(&sandbox_dir, &git_exe, &out_path)
        })
        .await
        .map_err(|e| RpcError::internal(format!("export package task failed: {e}")))?
        .map_err(|e| RpcError::invalid_request(e.to_string()))?;

        self.touch_activity().await;
        Ok(json!({ "ok": true, "report": report }))
    }

    pub(super) async fn handle_inspect_fictil_package(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let path_str = required_non_empty_str(&params, "path")?.to_string();
        self.touch_activity().await;

        let path = PathBuf::from(path_str);
        let report = tokio::task::spawn_blocking(move || inspect_fictil_package(&path))
            .await
            .map_err(|e| RpcError::internal(format!("inspect package task failed: {e}")))?
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;

        Ok(json!({ "report": report }))
    }

    pub(super) async fn handle_sync_app_upstream(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id_raw = params
            .get("app_id")
            .or_else(|| params.get("appId"))
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_params("app_id is required"))?;
        let app_id = validate_and_normalize_app_id(app_id_raw)?;

        let (root, settings, runtime_manager, _, _host_guard) = self.begin_host_op().await?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let manifest = read_manifest_if_present(&sandbox_dir).ok_or_else(|| {
            RpcError::invalid_request(format!("manifest not found for app '{app_id}'"))
        })?;
        let repo_url = manifest
            .source
            .url
            .clone()
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| {
                RpcError::invalid_request(
                    "this app has no upstream Git repository URL or local source directory configured in manifest.source.url",
                )
            })?;

        // Stop any running process for this app first so Windows file locks don't block 3-way merge.
        let _ = self.supervisor.stop_app(&app_id).await;

        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let proxy_overrides = resolve_proxy_env_overrides(settings.inherit_system_proxy);
        let proxy_pairs: Vec<(String, String)> = proxy_overrides.set.into_iter().collect();
        let sandbox_for_sync = sandbox_dir.clone();
        let manifest_for_sync = manifest.clone();

        let report = tokio::task::spawn_blocking(move || {
            let engine = SnapshotEngine::new(sandbox_for_sync, git_exe);
            engine.sync_upstream_and_merge(&repo_url, &manifest_for_sync, &proxy_pairs)
        })
        .await
        .map_err(|e| RpcError::internal(format!("upstream sync task failed: {e}")))?
        .map_err(|e| RpcError::internal(e.to_string()))?;

        // After a clean 3-way merge, automatically rebuild compiled/bundled artifacts or
        // refresh dependencies so the next launch runs the updated build immediately.
        // Merge commits and safety snapshots are already persisted, so rebuild errors are
        // surfaced as `rebuild_warning` rather than failing the RPC.
        let mut rebuilt = false;
        let mut rebuild_warning: Option<String> = None;
        if report.status == UpstreamSyncStatus::Merged {
            let latest_manifest = read_manifest_if_present(&sandbox_dir).unwrap_or(manifest);
            let has_output_binary = latest_manifest
                .build
                .as_ref()
                .and_then(|b| b.output_binary_trimmed())
                .is_some();
            let has_static_dist = latest_manifest
                .build
                .as_ref()
                .and_then(|b| b.static_dist_trimmed())
                .is_some();
            let deps_changed = touches_dependency_manifest(&report.changed_files);
            let is_compiled_native =
                latest_manifest.kind == AppKind::NativeGui && !latest_manifest.setup.is_empty();

            if has_output_binary {
                match self
                    .supervisor
                    .run_binary_build(&root, &settings, &app_id, &latest_manifest)
                    .await
                {
                    Ok(Ok(_)) => rebuilt = true,
                    Ok(Err(err)) | Err(err) => {
                        rebuild_warning =
                            Some(self.supervisor.redact_text(&root, &app_id, &err));
                    }
                }
            } else if has_static_dist {
                let setup_ok = if deps_changed && !latest_manifest.setup.is_empty() {
                    match self
                        .supervisor
                        .run_setup_commands(&root, &settings, &app_id, &latest_manifest)
                        .await
                    {
                        Ok(()) => true,
                        Err(err) => {
                            rebuild_warning =
                                Some(self.supervisor.redact_text(&root, &app_id, &err));
                            false
                        }
                    }
                } else {
                    true
                };
                if setup_ok {
                    match self
                        .supervisor
                        .run_static_build(&root, &settings, &app_id, &latest_manifest)
                        .await
                    {
                        Ok(Ok(_)) => rebuilt = true,
                        Ok(Err(err)) | Err(err) => {
                            rebuild_warning =
                                Some(self.supervisor.redact_text(&root, &app_id, &err));
                        }
                    }
                }
            } else if is_compiled_native || (deps_changed && !latest_manifest.setup.is_empty()) {
                match self
                    .supervisor
                    .run_setup_commands(&root, &settings, &app_id, &latest_manifest)
                    .await
                {
                    Ok(()) => rebuilt = true,
                    Err(err) => {
                        rebuild_warning =
                            Some(self.supervisor.redact_text(&root, &app_id, &err));
                    }
                }
            }
        }

        self.touch_activity().await;
        Ok(json!({
            "ok": true,
            "report": report,
            "rebuilt": rebuilt,
            "rebuild_warning": rebuild_warning,
        }))
    }

    pub(super) async fn handle_create_app_from_prompt(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let _ds_read = self.disk_saver_gate.try_read().map_err(|_| {
            RpcError::invalid_request("Disk Saver cleanup is currently running; retry shortly")
        })?;
        let prompt = required_non_empty_str(&params, "prompt")?.to_string();
        let preferred_name = optional_trimmed_str(&params, "name")?;
        let surface_raw = optional_trimmed_str(&params, "target_surface")?
            .or(optional_trimmed_str(&params, "targetSurface")?)
            .unwrap_or_else(|| "auto".to_string());
        let surface_hint = match surface_raw.to_ascii_lowercase().as_str() {
            "auto" => PromptSurfaceHint::Auto,
            "web_window" => PromptSurfaceHint::WebWindow,
            "desktop_widget" => PromptSurfaceHint::DesktopWidget,
            other => {
                return Err(RpcError::invalid_params(format!(
                    "unsupported target_surface '{other}'; expected 'auto', 'web_window', or 'desktop_widget'"
                )));
            }
        };

        let plan = select_starter_for_prompt(&prompt, surface_hint, preferred_name.as_deref())
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;

        let (root, settings, runtime_manager, registry, _import_guard) = {
            let mut state = self.state.lock().await;
            if self.supervisor.is_shutting_down() || self.update_installing.load(Ordering::SeqCst) {
                return Err(RpcError::invalid_request("daemon is shutting down"));
            }
            state.touch_activity();
            let ctx = require_context(&state)?;
            self.in_flight_imports.fetch_add(1, Ordering::SeqCst);
            let guard = InFlightGuard {
                counter: Arc::clone(&self.in_flight_imports),
            };
            (
                ctx.root.clone(),
                ctx.settings.clone(),
                ctx.runtime_manager.clone(),
                Arc::clone(&ctx.registry),
                guard,
            )
        };

        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));

        let imported = import_source_with_options(
            &root,
            &ImportSource::Template {
                template_id: plan.template_id.clone(),
            },
            Some(&plan.suggested_name),
            &git_exe,
            &settings.mirror_config,
            settings.inherit_system_proxy,
        )
        .await
        .map_err(|e| RpcError::internal(e.to_string()))?;

        // Copy manifest to `<sandbox>/fictil.manifest.json` and save approved start + initial snapshot.
        let ws_manifest_path = imported.workspace_dir.join("fictil.manifest.json");
        if let Ok(manifest) = FictilManifest::load(&ws_manifest_path) {
            let _ = manifest.save(&imported.sandbox_dir.join("fictil.manifest.json"));
            let _ = save_approved_start(&imported.sandbox_dir, &manifest);
            let sb_for_git = imported.sandbox_dir.clone();
            let git_for_snap = git_exe.clone();
            let manifest_for_snap = manifest.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let engine = SnapshotEngine::new(sb_for_git, git_for_snap);
                let _ = engine.init_or_sync(&manifest_for_snap);
                if engine.commit_snapshot("Initial starter from prompt").is_ok() {
                    let _ = engine.pin_upstream_ref(None);
                }
            })
            .await;
        }

        let now = current_utc_rfc3339();
        let app_id = imported.app_id.clone();
        let record = AppRecord {
            id: app_id.clone(),
            sync_id: None,
            name: imported.name.clone(),
            state: AppState::Draft,
            kind: plan.kind,
            sandbox_path: imported.sandbox_dir.clone(),
            shortcut_paths: Vec::new(),
            installed_tag: None,
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .upsert_app(&record)
                .map_err(|e| RpcError::internal(format!("failed inserting prompt app: {e}")))?;
            let _ = guard.upsert_app_permissions(&AppPermissionsRecord {
                app_id: app_id.clone(),
                isolation_level: IsolationLevel::AppContainer,
                network_policy: NetworkPolicy::Offline,
                allowed_domains: Vec::new(),
                granted_folders: Vec::new(),
                capabilities: Default::default(),
                appcontainer_sid: None,
                security_audit_json: None,
                updated_at: now,
            });
        }

        self.touch_activity().await;
        Ok(json!({
            "ok": true,
            "app_id": app_id,
            "name": imported.name,
            "template_id": plan.template_id,
            "is_widget": plan.is_widget,
            "kind": plan.kind,
            "prompt": prompt,
        }))
    }
}
