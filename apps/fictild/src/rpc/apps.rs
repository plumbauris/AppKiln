use crate::daemon::{current_utc_rfc3339, DaemonHandler, InFlightGuard};
use crate::jobs::{OnReadyCallback, StartJobParams};
use crate::rpc::{
    build_optional_provider, dir_size_no_follow, has_any_fictil_icon_file, optional_bool,
    optional_trimmed_str, optional_usize, parse_string_map, read_manifest_if_present,
    remove_dir_all_with_retry, require_context, required_non_empty_str,
    validate_and_normalize_app_id,
};
use crate::supervisor::{
    is_reparse_or_symlink, is_safe_file_within, load_and_normalize_manifest, LaunchOutcome,
    RebuildOutcome, ServeMode,
};
use fictil_agent::{
    import_source_with_options, save_approved_start, scan_workspace, touches_dependency_manifest,
    ImportResult, ImportSource, OnboardingTrustMode, SecretSubmission, SecurityAuditReport,
};
use fictil_core::{
    AiProviderKind, AppKind, AppPermissionsRecord, AppRecord, AppState, FictilManifest, FictilRoot,
    IsolationLevel, NetworkPolicy, RegistryDb, SecretRequirement, SecretStore, SourceMeta,
};
use fictil_gateway::GatewayServer;
use fictil_host::{
    create_app_shortcuts, ensure_app_icon, remove_shortcuts, IconSource, ShortcutOptions,
    ShortcutRequest, ShortcutRoots,
};
use fictil_ipc::RpcError;
use fictil_sandbox::RuntimeKind;
use fictil_snapshot::{RollbackReport, SnapshotEngine};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

const DELETE_JOB_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const DELETE_COMPANION_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const ROLLBACK_COMPANION_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Serialize)]
struct RollbackAppResult {
    report: RollbackReport,
    deps_synced: bool,
    relaunched: bool,
    rebuild_warning: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
struct InstallAppResult {
    app: AppRecord,
    installed_tag: String,
    tag_created: bool,
    icon_path: String,
    icon_source: IconSource,
    shortcut_paths: Vec<String>,
    static_built: bool,
}

#[derive(Clone, Debug, Serialize)]
struct UpdateShortcutsResult {
    app: AppRecord,
    shortcut_paths: Vec<String>,
    removed_shortcuts: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct UninstallAppResult {
    pub(super) ok: bool,
    pub(super) app_id: String,
    pub(super) removed_shortcuts: Vec<String>,
    pub(super) reclaimed_bytes: u64,
}

impl DaemonHandler {
    pub(super) async fn handle_import_source(&self, params: Value) -> Result<Value, RpcError> {
        let _ds_read = self.disk_saver_gate.try_read().map_err(|_| {
            RpcError::invalid_request("Disk Saver cleanup is currently running; retry shortly")
        })?;
        let source = parse_import_source(&params)?;
        let preferred_name = optional_trimmed_str(&params, "name")?;
        let await_install_plan = optional_bool(&params, "await_install_plan")?.unwrap_or(false);
        let initial_trust_mode = parse_optional_trust_mode(&params)?;

        // Increment `in_flight_imports` under `self.state` lock so `set_fictil_root`
        // and the idle-exit watchdog cannot race between snapshot and tracking.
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
        let driver = self
            .supervisor
            .driver()
            .ok_or_else(|| RpcError::invalid_request("fictil_root is not configured"))?;
        let git_exe = match runtime_manager.resolve_installed(RuntimeKind::MinGit) {
            Some(path) => path,
            None if matches!(
                source,
                ImportSource::GitUrl { .. } | ImportSource::Recipe { .. }
            ) && !host_git_available()
                && runtime_manager.has_asset(RuntimeKind::MinGit) =>
            {
                runtime_manager
                    .ensure_runtime_with_options(
                        RuntimeKind::MinGit,
                        settings.mirror_preset,
                        &settings.mirror_config,
                        settings.inherit_system_proxy,
                        None,
                    )
                    .await
                    .unwrap_or_else(|_| PathBuf::from("git"))
            }
            None => PathBuf::from("git"),
        };
        let provider = build_optional_provider(&root, &settings);

        // Perform import I/O outside DaemonState lock so polling/control RPCs stay responsive.
        let imported = import_source_with_options(
            &root,
            &source,
            preferred_name.as_deref(),
            &git_exe,
            &settings.mirror_config,
            settings.inherit_system_proxy,
        )
        .await
        .map_err(|e| RpcError::invalid_request(e.to_string()))?;

        if self.supervisor.is_shutting_down() {
            let dir = imported.sandbox_dir.clone();
            let _ = tokio::task::spawn_blocking(move || remove_dir_all_with_retry(&dir)).await;
            return Err(RpcError::invalid_request("daemon is shutting down"));
        }

        let workspace_manifest = imported.workspace_dir.join("fictil.manifest.json");
        let parsed_manifest = if is_safe_file_within(&imported.sandbox_dir, &workspace_manifest) {
            fs::read_to_string(&workspace_manifest)
                .ok()
                .and_then(|raw| {
                    serde_json::from_str::<FictilManifest>(raw.trim_start_matches('\u{feff}')).ok()
                })
        } else {
            None
        };
        let initial_kind = parsed_manifest
            .as_ref()
            .map(|m| m.kind)
            .unwrap_or(AppKind::Web);

        // Portable `.exe` imports (both direct PrebuiltExe and zero-shell CLI Web Shell)
        // generate a complete validated manifest + PE icon upfront and land straight in `Ready`
        // without running AI onboarding or prematurely spawning the executable.
        if matches!(source, ImportSource::PortableExe { .. }) {
            if let Some(ref manifest) = parsed_manifest {
                let _ = save_approved_start(&imported.sandbox_dir, manifest);
            }
            let now = current_utc_rfc3339();
            let app_id = imported.app_id.clone();
            let record = AppRecord {
                id: app_id.clone(),
                sync_id: None,
                name: imported.name.clone(),
                state: AppState::Draft,
                kind: initial_kind,
                sandbox_path: imported.sandbox_dir.clone(),
                shortcut_paths: vec![],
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
                    .map_err(|e| RpcError::internal(format!("failed to insert app record: {e}")))?;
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
            return Ok(json!({
                "job_id": "",
                "app_id": app_id,
                "immediate": true,
            }));
        }

        let now = current_utc_rfc3339();
        let record = AppRecord {
            id: imported.app_id.clone(),
            sync_id: None,
            name: imported.name.clone(),
            state: AppState::Importing,
            kind: initial_kind,
            sandbox_path: imported.sandbox_dir.clone(),
            shortcut_paths: vec![],
            installed_tag: None,
            created_at: now.clone(),
            updated_at: now,
        };
        {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .upsert_app(&record)
                .map_err(|e| RpcError::internal(format!("failed to insert app record: {e}")))?;
        }

        let app_id = imported.app_id.clone();
        let on_ready = make_on_ready_callback(Arc::clone(&registry));

        let job_id = self.jobs.start_job(StartJobParams {
            root,
            settings,
            settings_provider: self.settings_provider(),
            driver,
            git_exe,
            provider,
            imported,
            supervisor: Arc::clone(&self.supervisor),
            on_ready,
            await_install_plan,
            initial_trust_mode,
        });

        self.touch_activity().await;
        Ok(json!({
            "job_id": job_id,
            "app_id": app_id,
        }))
    }

    pub(super) async fn handle_retry_onboarding(&self, params: Value) -> Result<Value, RpcError> {
        let _ds_read = self.disk_saver_gate.try_read().map_err(|_| {
            RpcError::invalid_request("Disk Saver cleanup is currently running; retry shortly")
        })?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let await_install_plan = optional_bool(&params, "await_install_plan")?.unwrap_or(false);
        let initial_trust_mode = parse_optional_trust_mode(&params)?;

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

        let record = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read registry: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?
        };
        if record.state != AppState::Importing {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is already in '{:?}' state and does not need onboarding retry",
                record.state
            )));
        }

        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        let workspace_dir = sandbox_dir.join("workspace");
        let sandbox_ok = fs::symlink_metadata(&sandbox_dir)
            .map(|m| m.is_dir() && !is_reparse_or_symlink(&m))
            .unwrap_or(false);
        let workspace_ok = fs::symlink_metadata(&workspace_dir)
            .map(|m| m.is_dir() && !is_reparse_or_symlink(&m))
            .unwrap_or(false);
        if !sandbox_ok || !workspace_ok {
            return Err(RpcError::invalid_request(format!(
                "sandbox workspace for app '{app_id}' is missing or invalid; uninstall and re-import"
            )));
        }

        let workspace_manifest = workspace_dir.join("fictil.manifest.json");
        let source_meta = if is_safe_file_within(&sandbox_dir, &workspace_manifest) {
            fs::read_to_string(&workspace_manifest)
                .ok()
                .and_then(|raw| {
                    serde_json::from_str::<FictilManifest>(raw.trim_start_matches('\u{feff}')).ok()
                })
                .map(|m| m.source)
        } else {
            None
        }
        .unwrap_or(SourceMeta {
            source_type: "local".into(),
            url: None,
            imported_at: record.created_at.clone(),
        });

        let driver = self
            .supervisor
            .driver()
            .ok_or_else(|| RpcError::invalid_request("fictil_root is not configured"))?;
        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let provider = build_optional_provider(&root, &settings);

        let imported = ImportResult {
            app_id: app_id.clone(),
            name: record.name,
            sandbox_dir,
            workspace_dir,
            source_meta,
        };
        let on_ready = make_on_ready_callback(Arc::clone(&registry));
        let job_id = self
            .jobs
            .start_job_if_no_active_for_app(StartJobParams {
                root,
                settings,
                settings_provider: self.settings_provider(),
                driver,
                git_exe,
                provider,
                imported,
                supervisor: Arc::clone(&self.supervisor),
                on_ready,
                await_install_plan,
                initial_trust_mode,
            })
            .map_err(RpcError::invalid_request)?;

        self.touch_activity().await;
        Ok(json!({
            "job_id": job_id,
            "app_id": app_id,
        }))
    }

    pub(super) async fn handle_submit_app_secrets(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let job_id = optional_trimmed_str(&params, "job_id")?;
        let secrets = parse_string_map(&params, "secrets")?;
        let enable_byok_proxy = optional_bool(&params, "enable_byok_proxy")?.unwrap_or(false);

        let (root, settings, _, _) = self.snapshot_context().await?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }

        // Validate all secret keys up front before mutating DPAPI secrets or BYOK state.
        let mut validated_secrets: Vec<(String, String)> = Vec::with_capacity(secrets.len());
        let mut non_empty_secrets = HashMap::new();
        for (key, value) in secrets {
            let trimmed_key = key.trim();
            if trimmed_key.is_empty() || trimmed_key.contains('\0') || trimmed_key.contains('=') {
                return Err(RpcError::invalid_params(format!(
                    "invalid secret key name: {trimmed_key:?}"
                )));
            }
            if value.is_empty() {
                continue;
            }
            validated_secrets.push((trimmed_key.to_string(), value.clone()));
            non_empty_secrets.insert(trimmed_key.to_string(), value);
        }

        // Validate any target onboarding job before mutating DPAPI secrets or BYOK state.
        let has_waiting_job = self
            .jobs
            .can_submit_secrets(&app_id, job_id.as_deref())
            .map_err(RpcError::invalid_request)?;

        let secrets_path = root
            .try_app_secrets_path(&app_id)
            .map_err(|e| RpcError::internal(e.to_string()))?;
        for (key, value) in validated_secrets {
            SecretStore::set_secret(&secrets_path, &key, &value).map_err(|e| {
                RpcError::internal(format!("failed to persist app secret '{key}': {e}"))
            })?;
        }

        if enable_byok_proxy {
            self.supervisor
                .enable_byok_proxy(&root, &settings, &app_id)
                .map_err(RpcError::internal)?;
        } else if !has_waiting_job {
            self.supervisor.revoke_byok_proxy(&root, &app_id);
        }

        if has_waiting_job {
            self.jobs
                .try_submit_secrets(
                    &app_id,
                    job_id.as_deref(),
                    SecretSubmission {
                        env_values: non_empty_secrets,
                        enable_byok_proxy,
                    },
                )
                .map_err(RpcError::invalid_request)?;
        }

        let byok_enabled = self.supervisor.is_byok_enabled(&root, &app_id);
        Ok(json!({
            "ok": true,
            "byok_proxy_enabled": byok_enabled,
        }))
    }

    pub(super) async fn handle_launch_app(&self, params: Value) -> Result<Value, RpcError> {
        let (root, settings, _, registry, _host_guard) = self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let open_window = optional_bool(&params, "open_window")?.unwrap_or(true);
        let switch_to_window = optional_bool(&params, "switch_to_window")?.unwrap_or(false);
        let app_state = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get_app(&app_id).ok().flatten().map(|r| r.state)
        };
        if app_state == Some(AppState::Uninstalling) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being uninstalled"
            )));
        }

        // Strict single-surface mutual exclusion (Section 5.3):
        // If the app is currently pinned as an active desktop widget:
        // - normal launch focuses & flashes the widget instead of opening a duplicate window
        // - explicit `switch_to_window: true` detaches the widget (keeping backend warm!) and opens standalone window.
        if self.widget_host.is_widget_active(&app_id) {
            if !switch_to_window && open_window {
                let _ = self.widget_host.focus_widget(&app_id, true).await;
                let (kind, serve_mode, origin, root_pid) =
                    self.supervisor.app_runtime_info(&app_id).unwrap_or((
                        AppKind::Web,
                        ServeMode::StaticDist,
                        Some(GatewayServer::app_origin(&app_id)),
                        0,
                    ));
                self.touch_activity().await;
                let fallback_origin = GatewayServer::app_origin(&app_id);
                let outcome = LaunchOutcome {
                    app_id,
                    kind,
                    origin: origin.or(Some(fallback_origin)),
                    runner_pid: None,
                    root_pid,
                    serve_mode,
                    surface: Some("widget".to_string()),
                    widget_focused: true,
                };
                return serde_json::to_value(outcome).map_err(|e| {
                    RpcError::internal(format!("failed to serialize launch outcome: {e}"))
                });
            }
            if switch_to_window {
                {
                    let guard = registry
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Ok(Some(mut rec)) = guard.get_widget(&app_id) {
                        rec.enabled = false;
                        let _ = guard.upsert_widget(&rec);
                    }
                }
                let _ = self.widget_host.remove_widget(&app_id).await;
                self.window_hub.remove_control(&app_id);
            }
        }

        let outcome = self
            .supervisor
            .launch_app(
                &root,
                &settings,
                &app_id,
                app_state,
                open_window,
                false,
                &self.window_hub,
            )
            .await
            .map_err(|err| {
                if err == "manifest start command requires re-approval" {
                    RpcError::invalid_request(err)
                } else {
                    RpcError::internal(err)
                }
            })?;
        self.touch_activity().await;
        serde_json::to_value(outcome)
            .map_err(|e| RpcError::internal(format!("failed to serialize launch outcome: {e}")))
    }

    pub(super) async fn handle_stop_app(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        if self.widget_host.is_widget_active(&app_id) {
            let _ = self.widget_host.remove_widget(&app_id).await;
            if let Ok((_, _, _, registry)) = self.snapshot_context().await {
                let guard = registry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Ok(Some(mut rec)) = guard.get_widget(&app_id) {
                    rec.enabled = false;
                    let _ = guard.upsert_widget(&rec);
                }
            }
        }
        self.supervisor
            .stop_app(&app_id)
            .await
            .map_err(RpcError::internal)?;
        self.window_hub.remove_control(&app_id);
        self.touch_activity().await;
        Ok(json!({ "ok": true }))
    }

    pub(super) async fn handle_trigger_app_rebuild(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let (root, settings, _, _, _host_guard) = self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let _maint_guard = self
            .companion
            .begin_maintenance(&app_id)
            .map_err(RpcError::invalid_request)?;
        if self.supervisor.is_deleting(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being deleted"
            )));
        }
        if self.companion.is_rebuilding(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is already rebuilding"
            )));
        }
        let outcome = self
            .supervisor
            .rebuild_and_switch_to_static(&root, &settings, &app_id)
            .await
            .map_err(|err| RpcError::internal(self.supervisor.redact_text(&root, &app_id, &err)))?;
        match &outcome {
            RebuildOutcome::SwitchedToStatic { .. } => {
                self.companion.set_serve_mode(&app_id, ServeMode::StaticDist);
                self.companion.set_rebuild_warning(&app_id, None);
                self.window_hub.reload_page(&app_id).await;
            }
            RebuildOutcome::RebuiltBinary { .. } => {
                self.companion.set_rebuild_warning(&app_id, None);
            }
            RebuildOutcome::FallbackToDev { error } => {
                self.companion
                    .set_rebuild_warning(&app_id, Some(error.clone()));
            }
            RebuildOutcome::NotApplicable => {}
        }
        self.touch_activity().await;
        serde_json::to_value(outcome)
            .map_err(|e| RpcError::internal(format!("failed to serialize rebuild outcome: {e}")))
    }

    pub(super) async fn handle_list_app_snapshots(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let (root, _, runtime_manager, _) = self.snapshot_context().await?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        if !sandbox_dir.join(".fictil").join("history.git").exists() {
            return Ok(json!({ "snapshots": [] }));
        }
        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let snapshots = tokio::task::spawn_blocking(move || {
            SnapshotEngine::new(sandbox_dir, git_exe).list_snapshots()
        })
        .await
        .map_err(|e| RpcError::internal(format!("list snapshots task failed: {e}")))?
        .map_err(|e| RpcError::internal(format!("failed to list snapshots: {e}")))?;
        Ok(json!({ "snapshots": snapshots }))
    }

    pub(super) async fn handle_rollback_app_snapshot(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let (root, settings, runtime_manager, registry, _host_guard) =
            self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let target_rev = required_non_empty_str(&params, "target_rev")?.to_string();
        let restore_data = optional_bool(&params, "restore_data")?.unwrap_or(false);
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let manifest =
            load_and_normalize_manifest(&sandbox_dir, &app_id).map_err(RpcError::invalid_request)?;
        let app_state = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get_app(&app_id).ok().flatten().map(|r| r.state)
        };
        if app_state == Some(AppState::Uninstalling) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being uninstalled"
            )));
        }

        // Block concurrent Companion open/send/close/delete calls across rollback Steps 1-5.
        let _maintenance_guard = self
            .companion
            .begin_maintenance(&app_id)
            .map_err(RpcError::invalid_request)?;
        if self.supervisor.is_deleting(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being deleted"
            )));
        }

        // Step 1: cancel active Companion turn, wait, capture running/window state & uncommitted AI paths.
        if !self
            .companion
            .cancel_and_wait(&app_id, ROLLBACK_COMPANION_WAIT_TIMEOUT)
            .await
        {
            return Err(RpcError::internal(
                "Companion turn is still cancelling; retry rollback shortly",
            ));
        }
        let running_snapshot = self.supervisor.app_state_snapshot(&app_id);
        let was_widget = self.widget_host.is_widget_active(&app_id);
        let was_running = running_snapshot.is_some() || was_widget;
        let was_window_open = running_snapshot.is_some_and(|(_, win)| win);
        let uncommitted_paths = self.companion.get_uncommitted_paths(&app_id);

        // Step 2: detach widget if active, then stop the app to release all file, SQLite, and WebView2 handles.
        if was_widget {
            let _ = self.widget_host.remove_widget(&app_id).await;
        }
        self.supervisor
            .stop_app(&app_id)
            .await
            .map_err(RpcError::internal)?;
        self.window_hub.remove_control(&app_id);

        // Step 3: run safe rollback inside spawn_blocking, then diff from `safety_rev`
        // (which captured any uncommitted dirty edits, e.g. dirty package.json) to `target_rev`.
        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let rb_sandbox = sandbox_dir.clone();
        let rb_manifest = manifest.clone();
        let rb_target = target_rev.clone();
        let rb_uncommitted = uncommitted_paths.clone();
        let (report, mut changed_files) = tokio::task::spawn_blocking(move || {
            let engine = SnapshotEngine::new(rb_sandbox, git_exe);
            let report = engine.rollback(&rb_target, &rb_manifest, restore_data, &rb_uncommitted)?;
            let changed = match report.safety_rev.as_deref() {
                Some(safety_rev) => engine.changed_files_between(safety_rev, &report.target_rev)?,
                None => Vec::new(),
            };
            Ok::<_, fictil_snapshot::SnapshotError>((report, changed))
        })
        .await
        .map_err(|e| RpcError::internal(format!("rollback task failed: {e}")))?
        .map_err(|e| {
            RpcError::internal(
                self.supervisor
                    .redact_text(&root, &app_id, &format!("rollback failed: {e}")),
            )
        })?;

        for path in &uncommitted_paths {
            changed_files.push(path.to_string_lossy().replace('\\', "/"));
        }

        // Step 3 succeeded, so those uncommitted paths have been processed and reverted.
        self.companion.clear_uncommitted_paths(&app_id);

        // Step 4: sync dependencies if dependency manifests changed.
        let mut deps_synced = false;
        if touches_dependency_manifest(&changed_files) && !manifest.setup.is_empty() {
            self.supervisor
                .run_setup_commands(&root, &settings, &app_id, &manifest)
                .await
                .map_err(|err| {
                    RpcError::internal(self.supervisor.redact_text(&root, &app_id, &err))
                })?;
            deps_synced = true;
        }

        // Step 5: if app was running before rollback, relaunch (refreshing static build if Installed).
        let mut relaunched = false;
        let mut rebuild_warning = None;
        if was_running {
            let force_dev = if app_state == Some(AppState::Installed)
                && manifest.kind == AppKind::Web
                && manifest.build.is_some()
            {
                match self
                    .supervisor
                    .run_static_build(&root, &settings, &app_id, &manifest)
                    .await
                    .map_err(|err| {
                        RpcError::internal(self.supervisor.redact_text(&root, &app_id, &err))
                    })? {
                    Ok(_) => false,
                    Err(warn) => {
                        rebuild_warning = Some(warn);
                        true
                    }
                }
            } else {
                false
            };
            let launched = self
                .supervisor
                .launch_app(
                    &root,
                    &settings,
                    &app_id,
                    app_state,
                    was_window_open && !was_widget,
                    force_dev,
                    &self.window_hub,
                )
                .await
                .map_err(|err| {
                    RpcError::internal(self.supervisor.redact_text(&root, &app_id, &err))
                })?;
            if was_widget {
                let _ = self
                    .enable_widget_internal(&root, &settings, &registry, &app_id)
                    .await;
            }
            self.companion.set_serve_mode(&app_id, launched.serve_mode);
            self.companion
                .set_rebuild_warning(&app_id, rebuild_warning.clone());
            relaunched = true;
        }

        self.touch_activity().await;
        // Step 6: return full rollback outcome.
        let result = RollbackAppResult {
            report,
            deps_synced,
            relaunched,
            rebuild_warning,
        };
        serde_json::to_value(result)
            .map_err(|e| RpcError::internal(format!("failed to serialize rollback result: {e}")))
    }

    pub(super) async fn handle_get_app_logs(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let tail = optional_usize(&params, "tail")?;
        let (root, _, _, _) = self.snapshot_context().await?;
        let lines = self
            .supervisor
            .get_app_logs(&root, &app_id, tail)
            .map_err(RpcError::internal)?;
        Ok(json!({ "lines": lines }))
    }

    pub(super) async fn handle_get_app_secret_status(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let (root, settings, _, _) = self.snapshot_context().await?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let secrets_path = root
            .try_app_secrets_path(&app_id)
            .map_err(|e| RpcError::internal(e.to_string()))?;
        let configured_keys = SecretStore::list_keys(&secrets_path)
            .map_err(|e| RpcError::internal(format!("failed to list app secrets: {e}")))?;
        let byok_proxy_enabled = self.supervisor.is_byok_enabled(&root, &app_id);
        let byok_supported = !settings.ai.providers.is_empty()
            && settings.ai.resolve_active().protocol == AiProviderKind::OpenAiCompatible;

        let manifest_opt = read_manifest_if_present(&sandbox_dir);
        let trust_manifest_secrets = manifest_opt
            .as_ref()
            .is_some_and(|m| matches!(m.source.source_type.as_str(), "recipe" | "template"));
        let mut required: Vec<SecretRequirement> = manifest_opt
            .map(|m| m.required_secrets)
            .unwrap_or_default();
        let workspace_dir = sandbox_dir.join("workspace");
        if !trust_manifest_secrets && workspace_dir.is_dir() {
            if let Ok(Ok(report)) =
                tokio::task::spawn_blocking(move || scan_workspace(&workspace_dir)).await
            {
                let mut seen: HashSet<String> = required.iter().map(|r| r.env.clone()).collect();
                for req in report.detected_secrets {
                    if seen.insert(req.env.clone()) {
                        required.push(req);
                    }
                }
            }
        }

        Ok(json!({
            "configured_keys": configured_keys,
            "byok_proxy_enabled": byok_proxy_enabled,
            "byok_supported": byok_supported,
            "required": required,
        }))
    }

    pub(super) async fn handle_revoke_byok_proxy(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let (root, _, _, _) = self.snapshot_context().await?;
        self.supervisor.revoke_byok_proxy(&root, &app_id);
        Ok(json!({ "ok": true }))
    }

    pub(super) async fn handle_install_app(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let create_desktop_shortcut =
            optional_bool(&params, "create_desktop_shortcut")?.unwrap_or(true);
        let create_start_menu_shortcut =
            optional_bool(&params, "create_start_menu_shortcut")?.unwrap_or(true);
        let custom_icon_rel = optional_trimmed_str(&params, "custom_icon_rel")?;

        let (root, settings, runtime_manager, registry, _host_guard) =
            self.begin_host_op().await?;
        let _maint_guard = self
            .companion
            .begin_maintenance(&app_id)
            .map_err(RpcError::invalid_request)?;
        if self.supervisor.is_deleting(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being deleted"
            )));
        }
        if self.companion.is_rebuilding(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is currently rebuilding"
            )));
        }

        let app_record = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?
        };
        match app_record.state {
            AppState::Importing => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is still importing"
                )));
            }
            AppState::Uninstalling => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is being uninstalled"
                )));
            }
            AppState::Draft | AppState::Installed => {}
        }

        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        let is_real_sandbox = fs::symlink_metadata(&sandbox_dir)
            .map(|m| m.is_dir() && !is_reparse_or_symlink(&m))
            .unwrap_or(false);
        if !is_real_sandbox {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let manifest =
            load_and_normalize_manifest(&sandbox_dir, &app_id).map_err(RpcError::invalid_request)?;

        let want_shortcuts = create_desktop_shortcut || create_start_menu_shortcut;
        let launcher_exe = if want_shortcuts {
            Some(resolve_launcher_exe()?)
        } else {
            None
        };
        let shortcut_roots = if want_shortcuts || !app_record.shortcut_paths.is_empty() {
            Some(self.resolve_shortcut_roots().await?)
        } else {
            None
        };

        let mut static_built = false;
        let mut built_dist_dir = None;
        if manifest.kind == AppKind::Web && manifest.build.is_some() {
            match self
                .supervisor
                .run_static_build(&root, &settings, &app_id, &manifest)
                .await
            {
                Ok(Ok(dist_dir)) => {
                    static_built = true;
                    built_dist_dir = Some(dist_dir);
                }
                Ok(Err(build_err)) => {
                    let scrubbed = self.supervisor.redact_text(&root, &app_id, &build_err);
                    return Err(RpcError::invalid_request(format!(
                        "static build failed: {scrubbed}"
                    )));
                }
                Err(err) => {
                    let scrubbed = self.supervisor.redact_text(&root, &app_id, &err);
                    return Err(RpcError::internal(format!(
                        "static build failed: {scrubbed}"
                    )));
                }
            }
        }

        let display_name = if app_record.name.trim().is_empty() {
            manifest.name.clone()
        } else {
            app_record.name.clone()
        };

        let icon_sandbox = sandbox_dir.clone();
        let icon_app_id = app_id.clone();
        let icon_name = display_name.clone();
        let icon_rel = custom_icon_rel.clone();
        let icon_result = tokio::task::spawn_blocking(move || {
            ensure_app_icon(&icon_sandbox, &icon_app_id, &icon_name, icon_rel.as_deref())
        })
        .await
        .map_err(|e| RpcError::internal(format!("icon task failed: {e}")))?
        .map_err(|e| RpcError::invalid_request(format!("failed to prepare app icon: {e}")))?;

        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let snap_sandbox = sandbox_dir.clone();
        let snap_manifest = manifest.clone();
        let tag_created = tokio::task::spawn_blocking(move || {
            let engine = SnapshotEngine::new(snap_sandbox, git_exe);
            engine.init_or_sync(&snap_manifest)?;
            engine.commit_if_dirty("Install milestone v1", &snap_manifest)?;
            engine.ensure_milestone_tag("v1")
        })
        .await
        .map_err(|e| RpcError::internal(format!("snapshot milestone task failed: {e}")))?
        .map_err(|e| {
            RpcError::internal(
                self.supervisor
                    .redact_text(&root, &app_id, &format!("failed to tag milestone v1: {e}")),
            )
        })?;

        // Serialize cross-app shortcut creation + registry commit across shared Desktop/Start Menu dirs.
        let _shortcut_guard = self.shortcut_lock.lock().await;
        let created_paths: Vec<PathBuf> = if want_shortcuts {
            let req = ShortcutRequest {
                app_id: app_id.clone(),
                app_name: display_name.clone(),
                launcher_exe: launcher_exe.expect("resolved above when want_shortcuts is true"),
                icon_path: icon_result.icon_path.clone(),
                options: ShortcutOptions {
                    create_desktop: create_desktop_shortcut,
                    create_start_menu: create_start_menu_shortcut,
                },
            };
            let roots_for_create = shortcut_roots
                .clone()
                .expect("resolved above when want_shortcuts is true");
            tokio::task::spawn_blocking(move || create_app_shortcuts(&req, &roots_for_create))
                .await
                .map_err(|e| RpcError::internal(format!("create shortcuts task failed: {e}")))?
                .map_err(|e| RpcError::internal(format!("failed to create shortcuts: {e}")))?
        } else {
            Vec::new()
        };

        let old_paths: Vec<PathBuf> = app_record
            .shortcut_paths
            .iter()
            .map(PathBuf::from)
            .collect();
        let new_paths_str: Vec<String> = created_paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let updated_record = AppRecord {
            id: app_record.id.clone(),
            sync_id: app_record.sync_id.clone(),
            name: display_name,
            state: AppState::Installed,
            kind: manifest.kind,
            sandbox_path: sandbox_dir.clone(),
            shortcut_paths: new_paths_str.clone(),
            installed_tag: Some("v1".to_string()),
            created_at: app_record.created_at.clone(),
            updated_at: current_utc_rfc3339(),
        };

        commit_shortcut_registry_update(
            &registry,
            &updated_record,
            &old_paths,
            &created_paths,
            shortcut_roots.as_ref(),
            "failed to persist installed app record",
        )
        .await?;
        drop(_shortcut_guard);

        if let Some(dist_dir) = built_dist_dir {
            if !self.companion.has_session(&app_id)
                && self.supervisor.current_serve_mode(&app_id) == Some(ServeMode::DevServer)
            {
                match self
                    .supervisor
                    .switch_running_to_static_dir(&app_id, dist_dir)
                    .await
                {
                    Ok(true) => {
                        self.window_hub.reload_page(&app_id).await;
                    }
                    Ok(false) => {}
                    Err(err) => {
                        eprintln!(
                            "fictild: failed to switch '{app_id}' from dev_server to static_dist: {}",
                            self.supervisor.redact_text(&root, &app_id, &err)
                        );
                    }
                }
            }
        }

        self.touch_activity().await;
        let result = InstallAppResult {
            app: updated_record,
            installed_tag: "v1".to_string(),
            tag_created,
            icon_path: icon_result.icon_path.to_string_lossy().into_owned(),
            icon_source: icon_result.source,
            shortcut_paths: new_paths_str,
            static_built,
        };
        serde_json::to_value(result)
            .map_err(|e| RpcError::internal(format!("failed to serialize install result: {e}")))
    }

    pub(super) async fn handle_update_app_shortcuts(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let create_desktop_shortcut = optional_bool(&params, "create_desktop_shortcut")?
            .ok_or_else(|| {
                RpcError::invalid_params("missing boolean field 'create_desktop_shortcut'")
            })?;
        let create_start_menu_shortcut = optional_bool(&params, "create_start_menu_shortcut")?
            .ok_or_else(|| {
                RpcError::invalid_params("missing boolean field 'create_start_menu_shortcut'")
            })?;

        let (root, _, _, registry, _host_guard) = self.begin_host_op().await?;
        let _maint_guard = self
            .companion
            .begin_maintenance(&app_id)
            .map_err(RpcError::invalid_request)?;
        if self.supervisor.is_deleting(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being deleted"
            )));
        }

        let app_record = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?
        };
        match app_record.state {
            AppState::Uninstalling => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is being uninstalled"
                )));
            }
            AppState::Importing => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is still importing"
                )));
            }
            AppState::Draft => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' must be installed before updating shortcuts"
                )));
            }
            AppState::Installed => {}
        }

        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        let want_shortcuts = create_desktop_shortcut || create_start_menu_shortcut;
        let old_paths: Vec<PathBuf> = app_record
            .shortcut_paths
            .iter()
            .map(PathBuf::from)
            .collect();
        let shortcut_roots = if want_shortcuts || !old_paths.is_empty() {
            Some(self.resolve_shortcut_roots().await?)
        } else {
            None
        };

        let prepared_shortcut_req = if want_shortcuts {
            let is_real_sandbox = fs::symlink_metadata(&sandbox_dir)
                .map(|m| m.is_dir() && !is_reparse_or_symlink(&m))
                .unwrap_or(false);
            if !is_real_sandbox {
                return Err(RpcError::invalid_request(format!(
                    "sandbox not found for app '{app_id}'"
                )));
            }
            let launcher_exe = resolve_launcher_exe()?;
            let existing_icon = sandbox_dir.join(".fictil").join("icon.ico");
            let icon_path = if is_safe_file_within(&sandbox_dir, &existing_icon) {
                existing_icon
            } else {
                let icon_sandbox = sandbox_dir.clone();
                let icon_app_id = app_id.clone();
                let icon_name = app_record.name.clone();
                tokio::task::spawn_blocking(move || {
                    ensure_app_icon(&icon_sandbox, &icon_app_id, &icon_name, None)
                })
                .await
                .map_err(|e| RpcError::internal(format!("icon task failed: {e}")))?
                .map_err(|e| RpcError::internal(format!("failed to prepare app icon: {e}")))?
                .icon_path
            };
            Some(ShortcutRequest {
                app_id: app_id.clone(),
                app_name: app_record.name.clone(),
                launcher_exe,
                icon_path,
                options: ShortcutOptions {
                    create_desktop: create_desktop_shortcut,
                    create_start_menu: create_start_menu_shortcut,
                },
            })
        } else {
            None
        };

        // Serialize cross-app shortcut creation + registry commit across shared Desktop/Start Menu dirs.
        let _shortcut_guard = self.shortcut_lock.lock().await;
        let created_paths: Vec<PathBuf> = if let Some(req) = prepared_shortcut_req {
            let roots_for_create = shortcut_roots
                .clone()
                .expect("resolved above when want_shortcuts is true");
            tokio::task::spawn_blocking(move || create_app_shortcuts(&req, &roots_for_create))
                .await
                .map_err(|e| RpcError::internal(format!("update shortcuts task failed: {e}")))?
                .map_err(|e| RpcError::internal(format!("failed to update shortcuts: {e}")))?
        } else {
            Vec::new()
        };

        let new_paths_str: Vec<String> = created_paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let mut updated_record = app_record.clone();
        updated_record.shortcut_paths = new_paths_str.clone();
        updated_record.updated_at = current_utc_rfc3339();

        let removed_shortcuts = commit_shortcut_registry_update(
            &registry,
            &updated_record,
            &old_paths,
            &created_paths,
            shortcut_roots.as_ref(),
            "failed to persist updated shortcuts",
        )
        .await?;
        drop(_shortcut_guard);

        self.touch_activity().await;
        let result = UpdateShortcutsResult {
            app: updated_record,
            shortcut_paths: new_paths_str,
            removed_shortcuts,
        };
        serde_json::to_value(result)
            .map_err(|e| RpcError::internal(format!("failed to serialize shortcut result: {e}")))
    }

    pub(super) async fn handle_uninstall_app(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let result = self.teardown_and_uninstall_app(app_id, true).await?;
        serde_json::to_value(result)
            .map_err(|e| RpcError::internal(format!("failed to serialize uninstall result: {e}")))
    }

    pub(super) async fn teardown_and_uninstall_app(
        &self,
        app_id: String,
        cancel_studio_assistant: bool,
    ) -> Result<UninstallAppResult, RpcError> {
        let (root, _, _, registry, _host_guard) = self.begin_host_op().await?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;

        // Mark deleting and cancel any in-flight launch FIRST so racing opens/sends/launches
        // are rejected while active onboarding jobs, Companion turns, and external Studio assistant ops cancel.
        let _delete_guard = self.supervisor.begin_delete(&app_id);

        // Cancel active onboarding jobs and Companion turns first so nothing writes to <sandbox> during deletion.
        if !self
            .jobs
            .cancel_for_app_and_wait(&app_id, DELETE_JOB_WAIT_TIMEOUT)
            .await
        {
            return Err(RpcError::internal(
                "onboarding job is still cancelling; retry uninstall_app shortly",
            ));
        }
        if !self
            .companion
            .cancel_and_wait(&app_id, DELETE_COMPANION_WAIT_TIMEOUT)
            .await
        {
            return Err(RpcError::internal(
                "Companion turn is still cancelling; retry uninstall_app shortly",
            ));
        }
        // Only cancel/wait on Studio assistant for external uninstall/delete requests;
        // skipping when invoked from `DaemonHostActions::uninstall_app` avoids self-deadlock.
        if cancel_studio_assistant
            && !self
                .studio_assistant
                .cancel_and_wait(DELETE_COMPANION_WAIT_TIMEOUT)
                .await
        {
            return Err(RpcError::internal(
                "Studio assistant turn is still cancelling; retry uninstall_app shortly",
            ));
        }

        let _maintenance_guard = self
            .companion
            .begin_maintenance(&app_id)
            .map_err(|err| {
                RpcError::invalid_request(format!("{err}; retry uninstall_app shortly"))
            })?;

        let launch_lock = self.supervisor.app_launch_lock(&app_id);
        let _launch_guard = launch_lock.lock().await;

        // Persist `Uninstalling` BEFORE destructive teardown so a crash mid-uninstall
        // leaves the app blocked from launching/installing and cleanly recoverable.
        let stored_shortcut_paths: Vec<PathBuf> = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(mut rec) = guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
            {
                let paths = rec.shortcut_paths.iter().map(PathBuf::from).collect();
                if rec.state != AppState::Uninstalling {
                    rec.state = AppState::Uninstalling;
                    rec.updated_at = current_utc_rfc3339();
                    guard.upsert_app(&rec).map_err(|e| {
                        RpcError::internal(format!("failed to mark app uninstalling: {e}"))
                    })?;
                }
                paths
            } else {
                Vec::new()
            }
        };

        // Purge per-origin storage from shared widget-host WebView2 before tearing down
        // the app backend/sandbox so deleted apps never leave cookies/localStorage/IndexedDB behind.
        self.widget_host
            .purge_origin_and_remove(&app_id, &GatewayServer::app_origin(&app_id))
            .await;
        self.supervisor
            .stop_app_locked(&app_id)
            .await
            .map_err(RpcError::internal)?;
        self.companion.remove_session(&app_id);
        self.window_hub.clear_app(&app_id);
        self.supervisor.revoke_byok_proxy(&root, &app_id);
        self.gateway.revoke_egress_policy(&app_id);
        self.security.clear_app(&app_id);
        if self
            .security
            .guard_client()
            .query_status()
            .await
            .pipe_reachable
        {
            let _ = self.security.guard_client().remove_policy(&app_id).await;
        }
        self.supervisor.destroy_app_sandbox(&app_id).await;
        self.supervisor.clear_app_data(&app_id);

        let removed_shortcuts: Vec<String> = if !stored_shortcut_paths.is_empty() {
            let shortcut_roots = self.resolve_shortcut_roots().await?;
            let _shortcut_guard = self.shortcut_lock.lock().await;
            tokio::task::spawn_blocking(move || {
                remove_shortcuts(&stored_shortcut_paths, &shortcut_roots)
            })
            .await
            .map_err(|e| RpcError::internal(format!("remove shortcuts task failed: {e}")))?
            .map_err(|e| RpcError::internal(format!("failed to remove shortcuts: {e}")))?
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
        } else {
            Vec::new()
        };

        let reclaimed_bytes = match fs::symlink_metadata(&sandbox_dir) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
            Err(err) => {
                return Err(RpcError::internal(format!(
                    "failed to inspect sandbox directory {}: {err}",
                    sandbox_dir.display()
                )));
            }
            Ok(_) => {
                let dir_to_remove = sandbox_dir.clone();
                tokio::task::spawn_blocking(move || {
                    let bytes = dir_size_no_follow(&dir_to_remove);
                    remove_dir_all_with_retry(&dir_to_remove)?;
                    Ok::<u64, std::io::Error>(bytes)
                })
                .await
                .map_err(|e| RpcError::internal(format!("delete cleanup task failed: {e}")))?
                .map_err(|e| {
                    RpcError::internal(format!(
                        "failed to remove sandbox directory {}: {e}",
                        sandbox_dir.display()
                    ))
                })?
            }
        };

        let remaining_widgets_empty = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .delete_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to delete app record: {e}")))?;
            guard
                .list_widgets()
                .map(|rows| rows.is_empty())
                .unwrap_or(false)
        };
        if remaining_widgets_empty && !self.widget_host.has_active_widgets() {
            let widget_wv2_dir = root.widget_host_webview2_dir();
            if widget_wv2_dir.exists() {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = remove_dir_all_with_retry(&widget_wv2_dir);
                })
                .await;
            }
        }
        {
            let mut state = self.state.lock().await;
            state.running_apps.remove(&app_id);
            state.touch_activity();
        }

        Ok(UninstallAppResult {
            ok: true,
            app_id,
            removed_shortcuts,
            reclaimed_bytes,
        })
    }

    pub(super) async fn handle_delete_app(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        self.teardown_and_uninstall_app(app_id, true).await?;
        Ok(json!({ "ok": true }))
    }
}

fn host_git_available() -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        dir.join("git.exe").is_file()
            || dir.join("git.cmd").is_file()
            || dir.join("git").is_file()
    })
}

pub(crate) fn parse_import_source(params: &Value) -> Result<ImportSource, RpcError> {
    let source_type = required_non_empty_str(params, "source_type")?;
    match source_type {
        "git" => {
            let url = required_non_empty_str(params, "url")?;
            Ok(ImportSource::GitUrl {
                url: url.to_string(),
            })
        }
        "local_dir" => {
            let path = required_non_empty_str(params, "path")?;
            Ok(ImportSource::LocalDir {
                path: PathBuf::from(path),
            })
        }
        "zip" => {
            let path = required_non_empty_str(params, "path")?;
            Ok(ImportSource::ZipFile {
                path: PathBuf::from(path),
            })
        }
        "template" => {
            let template_id = required_non_empty_str(params, "template_id")?;
            Ok(ImportSource::Template {
                template_id: template_id.to_string(),
            })
        }
        "recipe" => {
            let recipe_id = required_non_empty_str(params, "recipe_id")?;
            Ok(ImportSource::Recipe {
                recipe_id: recipe_id.to_string(),
            })
        }
        "portable_exe" => {
            let path = required_non_empty_str(params, "path")?;
            let wrap_cli_with_web_shell =
                optional_bool(params, "wrap_cli_with_web_shell")?.unwrap_or(false);
            Ok(ImportSource::PortableExe {
                path: PathBuf::from(path),
                wrap_cli_with_web_shell,
            })
        }
        "fictil_package" => {
            let path = required_non_empty_str(params, "path")?;
            Ok(ImportSource::FictilPackage {
                path: PathBuf::from(path),
            })
        }
        other => Err(RpcError::invalid_params(format!(
            "unsupported source_type '{other}'; expected 'git', 'local_dir', 'zip', 'template', 'recipe', 'portable_exe', or 'fictil_package'"
        ))),
    }
}

async fn rollback_new_shortcuts(
    newly_created: Vec<PathBuf>,
    shortcut_roots: Option<&ShortcutRoots>,
) {
    if newly_created.is_empty() {
        return;
    }
    if let Some(roots) = shortcut_roots.cloned() {
        let _ =
            tokio::task::spawn_blocking(move || remove_shortcuts(&newly_created, &roots)).await;
    }
}

async fn commit_shortcut_registry_update(
    registry: &Arc<StdMutex<RegistryDb>>,
    updated_record: &AppRecord,
    old_paths: &[PathBuf],
    created_paths: &[PathBuf],
    shortcut_roots: Option<&ShortcutRoots>,
    persist_err_label: &str,
) -> Result<Vec<String>, RpcError> {
    let stale_paths = diff_paths_not_in(old_paths, created_paths);
    let newly_created = diff_paths_not_in(created_paths, old_paths);

    // Remove stale shortcuts BEFORE committing registry.db so a removal failure
    // rolls back newly created shortcuts and leaves registry.db tracking all surviving links.
    let removed_shortcuts: Vec<String> = if !stale_paths.is_empty() {
        if let Some(roots_for_cleanup) = shortcut_roots.cloned() {
            let remove_res = tokio::task::spawn_blocking(move || {
                remove_shortcuts(&stale_paths, &roots_for_cleanup)
            })
            .await
            .map_err(|e| RpcError::internal(format!("remove shortcuts task failed: {e}")));
            match remove_res {
                Ok(Ok(removed)) => removed
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
                Ok(Err(err)) => {
                    rollback_new_shortcuts(newly_created, shortcut_roots).await;
                    return Err(RpcError::internal(format!(
                        "failed to remove stale shortcuts: {err}"
                    )));
                }
                Err(rpc_err) => {
                    rollback_new_shortcuts(newly_created, shortcut_roots).await;
                    return Err(rpc_err);
                }
            }
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let upsert_res = {
        let guard = registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.upsert_app(updated_record)
    };
    if let Err(err) = upsert_res {
        rollback_new_shortcuts(newly_created, shortcut_roots).await;
        return Err(RpcError::internal(format!("{persist_err_label}: {err}")));
    }

    Ok(removed_shortcuts)
}

fn parse_optional_trust_mode(params: &Value) -> Result<Option<OnboardingTrustMode>, RpcError> {
    let Some(raw) = optional_trimmed_str(params, "trust_mode")? else {
        return Ok(None);
    };
    serde_json::from_value(json!(raw))
        .map(Some)
        .map_err(|e| RpcError::invalid_params(format!("invalid trust_mode '{raw}': {e}")))
}

fn make_on_ready_callback(registry: Arc<StdMutex<RegistryDb>>) -> OnReadyCallback {
    Arc::new(
        move |job_root: &FictilRoot,
              manifest: &FictilManifest,
              audit: Option<&SecurityAuditReport>| {
            let now = current_utc_rfc3339();
            let sandbox_path = job_root
                .try_sandbox_dir(&manifest.id)
                .unwrap_or_else(|_| job_root.sandboxes_dir().join(&manifest.id));
            if !has_any_fictil_icon_file(&sandbox_path) {
                let _ = ensure_app_icon(&sandbox_path, &manifest.id, &manifest.name, None);
            }
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let created_at = guard
                .get_app(&manifest.id)
                .ok()
                .flatten()
                .map(|r| r.created_at)
                .unwrap_or_else(|| now.clone());
            let record = AppRecord {
                id: manifest.id.clone(),
                sync_id: None,
                name: manifest.name.clone(),
                state: AppState::Draft,
                kind: manifest.kind,
                sandbox_path,
                shortcut_paths: vec![],
                installed_tag: None,
                created_at,
                updated_at: now.clone(),
            };
            let _ = guard.upsert_app(&record);

            if let Some(ref declared) = manifest.declared_permissions {
                let existing = guard.get_app_permissions(&manifest.id).ok().flatten();
                let audit_json = audit
                    .and_then(|r| serde_json::to_string(r).ok())
                    .or_else(|| existing.as_ref().and_then(|e| e.security_audit_json.clone()));
                let perms_record = AppPermissionsRecord {
                    app_id: manifest.id.clone(),
                    isolation_level: declared.isolation_level,
                    network_policy: declared.network_policy,
                    allowed_domains: declared.allowed_domains.clone(),
                    granted_folders: existing
                        .as_ref()
                        .map(|e| e.granted_folders.clone())
                        .unwrap_or_default(),
                    capabilities: declared.capabilities.clone(),
                    appcontainer_sid: existing.and_then(|e| e.appcontainer_sid),
                    security_audit_json: audit_json,
                    updated_at: now,
                };
                let _ = guard.upsert_app_permissions(&perms_record);
            }
        },
    )
}

fn resolve_launcher_exe() -> Result<PathBuf, RpcError> {
    let exe = std::env::current_exe()
        .map_err(|e| RpcError::internal(format!("failed to locate fictild executable: {e}")))?
        .with_file_name("fictil-launcher.exe");
    if !exe.is_file() {
        return Err(RpcError::internal(format!(
            "fictil-launcher.exe not found next to fictild ({})",
            exe.display()
        )));
    }
    Ok(exe)
}

fn normalize_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('/', "\\");
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw
    };
    stripped.to_lowercase()
}

fn diff_paths_not_in(candidates: &[PathBuf], keep: &[PathBuf]) -> Vec<PathBuf> {
    let keep_keys: HashSet<String> = keep.iter().map(|p| normalize_path_key(p)).collect();
    candidates
        .iter()
        .filter(|p| !keep_keys.contains(&normalize_path_key(p)))
        .cloned()
        .collect()
}
