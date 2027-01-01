use crate::daemon::DaemonHandler;
use crate::rpc::{
    build_global_redactor, optional_bool, optional_trimmed_str, read_manifest_if_present,
    required_non_empty_str, validate_and_normalize_app_id,
};
use crate::studio_assistant::StartStudioTurnParams;
use crate::supervisor::{
    is_reparse_or_symlink, load_and_normalize_manifest, redact_byok_token_patterns,
};
use async_trait::async_trait;
use fictil_agent::{
    build_provider_for_target, list_curated_recipes, scan_workspace, AgentError, ApprovalDecision,
    StudioAppSandboxTarget, StudioHostActions, StudioImportAppRequest, StudioStartedJobRef,
};
use fictil_core::{
    AppKind, AppRecord, AppState, FictilManifest, ManifestCommand, ReadinessSpec, SecretStore,
    SourceMeta, UiLanguage, WindowSpec,
};
use fictil_host::inspect_storage_usage;
use fictil_ipc::RpcError;
use fictil_sandbox::RuntimeKind;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const RESET_STUDIO_ASSISTANT_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct DaemonHostActions {
    pub(crate) handler: Arc<DaemonHandler>,
}

#[async_trait]
impl StudioHostActions for DaemonHostActions {
    async fn list_apps(&self) -> Result<Value, AgentError> {
        let (root, _, _, registry) = self
            .handler
            .snapshot_context()
            .await
            .map_err(rpc_err_to_agent_err)?;
        let running_set: HashSet<String> = {
            let state = self.handler.state.lock().await;
            let mut set: HashSet<String> = state.running_apps.keys().cloned().collect();
            set.extend(self.handler.supervisor.running_app_ids());
            set
        };
        let apps = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .list_apps()
                .map_err(|e| AgentError::ToolExecution(format!("failed to list apps: {e}")))?
        };
        let mut entries = Vec::with_capacity(apps.len());
        for app in apps {
            let running = running_set.contains(&app.id);
            let latest_job = self.handler.jobs.latest_job_for_app(&app.id).map(|job| {
                let redacted_error = job.error.as_deref().map(|err| {
                    let app_redactor = self
                        .handler
                        .supervisor
                        .build_redactor_for_app(&root, &app.id);
                    redact_byok_token_patterns(&app_redactor.redact(err))
                });
                json!({
                    "job_id": job.job_id,
                    "phase": job.phase,
                    "error": redacted_error,
                })
            });
            entries.push(json!({
                "id": app.id,
                "name": app.name,
                "state": app.state,
                "kind": app.kind,
                "running": running,
                "installed_tag": app.installed_tag,
                "latest_onboarding_job": latest_job,
                "created_at": app.created_at,
                "updated_at": app.updated_at,
            }));
        }
        Ok(json!({ "apps": entries }))
    }

    async fn get_app_diagnostics(
        &self,
        app_id: &str,
        log_lines: usize,
    ) -> Result<Value, AgentError> {
        let app_id = validate_and_normalize_app_id(app_id).map_err(rpc_err_to_agent_err)?;
        let (root, _, _, registry) = self
            .handler
            .snapshot_context()
            .await
            .map_err(rpc_err_to_agent_err)?;
        let app = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .map_err(|e| AgentError::ToolExecution(format!("failed to read registry: {e}")))?
                .ok_or_else(|| AgentError::ToolExecution(format!("app '{app_id}' not found")))?
        };
        let state_running = {
            let state = self.handler.state.lock().await;
            state.running_apps.contains_key(&app_id)
        };
        let running = state_running || self.handler.supervisor.app_state_snapshot(&app_id).is_some();
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| AgentError::ToolExecution(e.to_string()))?;
        let manifest = read_manifest_if_present(&sandbox_dir);
        let log_limit = log_lines.clamp(1, 120);
        let app_logs_tail = self
            .handler
            .supervisor
            .get_app_logs(&root, &app_id, Some(log_limit))
            .unwrap_or_default();
        let latest_onboarding_job = self.handler.jobs.latest_job_for_app(&app_id).map(|mut job| {
            let keep_from = job.logs.len().saturating_sub(log_limit);
            if keep_from > 0 {
                job.logs.drain(..keep_from);
            }
            job
        });
        let compatibility_scan = if app.state == AppState::Importing {
            let workspace_dir = sandbox_dir.join("workspace");
            if workspace_dir.is_dir() {
                tokio::task::spawn_blocking(move || scan_workspace(&workspace_dir))
                    .await
                    .ok()
                    .and_then(Result::ok)
            } else {
                None
            }
        } else {
            None
        };

        let mut payload = json!({
            "app": app,
            "running": running,
            "manifest": manifest,
            "latest_onboarding_job": latest_onboarding_job,
            "app_logs_tail": app_logs_tail,
            "compatibility_scan": compatibility_scan,
        });
        let app_redactor = self
            .handler
            .supervisor
            .build_redactor_for_app(&root, &app_id);
        let redact = |s: &str| redact_byok_token_patterns(&app_redactor.redact(s));
        redact_json_strings(&mut payload, &redact);
        Ok(payload)
    }

    async fn get_environment_status(&self) -> Result<Value, AgentError> {
        let (root, settings, runtime_manager, _) = self
            .handler
            .snapshot_context()
            .await
            .map_err(rpc_err_to_agent_err)?;
        let daemon_status = {
            let mut state = self.handler.state.lock().await;
            state.prune_dead_pids();
            let managed = self.handler.supervisor.running_app_ids();
            state.snapshot_status(
                self.handler.gateway.port(),
                self.handler.gateway.pac_url(),
                managed,
            )
        };
        let runtimes = runtime_manager.status_all();
        let storage_root = root.clone();
        let storage = tokio::task::spawn_blocking(move || inspect_storage_usage(&storage_root))
            .await
            .ok()
            .and_then(Result::ok);
        Ok(json!({
            "daemon": daemon_status,
            "runtimes": runtimes,
            "settings": {
                "mirrorPreset": settings.mirror_preset,
                "inheritSystemProxy": settings.inherit_system_proxy,
                "downloadDir": settings.download_dir,
                "language": settings.language,
                "themeMode": settings.theme_mode,
            },
            "storage": storage,
        }))
    }

    async fn list_curated_recipes(&self) -> Result<Value, AgentError> {
        Ok(json!({ "recipes": list_curated_recipes() }))
    }

    async fn import_app(
        &self,
        req: StudioImportAppRequest,
    ) -> Result<StudioStartedJobRef, AgentError> {
        let mut params = serde_json::Map::new();
        params.insert("source_type".into(), Value::String(req.source_type));
        if let Some(url) = req.url {
            params.insert("url".into(), Value::String(url));
        }
        if let Some(path) = req.path {
            params.insert("path".into(), Value::String(path));
        }
        if let Some(recipe_id) = req.recipe_id {
            params.insert("recipe_id".into(), Value::String(recipe_id));
        }
        if let Some(name) = req.name {
            params.insert("name".into(), Value::String(name));
        }
        let res = self
            .handler
            .handle_import_source(Value::Object(params))
            .await
            .map_err(rpc_err_to_agent_err)?;
        extract_started_job_ref(&res)
    }

    async fn retry_app_onboarding(&self, app_id: &str) -> Result<StudioStartedJobRef, AgentError> {
        let res = self
            .handler
            .handle_retry_onboarding(json!({ "app_id": app_id }))
            .await
            .map_err(rpc_err_to_agent_err)?;
        extract_started_job_ref(&res)
    }

    async fn launch_app(&self, app_id: &str) -> Result<Value, AgentError> {
        self.handler
            .handle_launch_app(json!({ "app_id": app_id }))
            .await
            .map_err(rpc_err_to_agent_err)
    }

    async fn stop_app(&self, app_id: &str) -> Result<Value, AgentError> {
        self.handler
            .handle_stop_app(json!({ "app_id": app_id }))
            .await
            .map_err(rpc_err_to_agent_err)
    }

    async fn rebuild_app(&self, app_id: &str) -> Result<Value, AgentError> {
        self.handler
            .handle_trigger_app_rebuild(json!({ "app_id": app_id }))
            .await
            .map_err(rpc_err_to_agent_err)
    }

    async fn install_runtime(&self, kind: &str) -> Result<Value, AgentError> {
        self.handler
            .handle_ensure_runtime(json!({ "kind": kind }))
            .await
            .map_err(rpc_err_to_agent_err)
    }

    async fn update_network_settings(
        &self,
        mirror_preset: Option<String>,
        inherit_system_proxy: Option<bool>,
    ) -> Result<Value, AgentError> {
        let mut patch = serde_json::Map::new();
        if let Some(preset) = mirror_preset {
            patch.insert("mirrorPreset".into(), Value::String(preset));
        }
        if let Some(inherit) = inherit_system_proxy {
            patch.insert("inheritSystemProxy".into(), Value::Bool(inherit));
        }
        if patch.is_empty() {
            return Err(AgentError::ToolExecution(
                "provide at least one of 'mirror_preset' or 'inherit_system_proxy'".into(),
            ));
        }
        let updated = self
            .handler
            .handle_update_settings(Value::Object(patch))
            .await
            .map_err(rpc_err_to_agent_err)?;
        Ok(json!({
            "mirrorPreset": updated["mirrorPreset"],
            "inheritSystemProxy": updated["inheritSystemProxy"],
        }))
    }

    async fn uninstall_app(&self, app_id: &str) -> Result<Value, AgentError> {
        let app_id = validate_and_normalize_app_id(app_id).map_err(rpc_err_to_agent_err)?;
        let result = self
            .handler
            .teardown_and_uninstall_app(app_id, false)
            .await
            .map_err(rpc_err_to_agent_err)?;
        serde_json::to_value(result).map_err(|e| {
            AgentError::ToolExecution(format!("failed to serialize uninstall result: {e}"))
        })
    }

    async fn resolve_app_sandbox(
        &self,
        app_id: &str,
        for_write_or_exec: bool,
    ) -> Result<StudioAppSandboxTarget, AgentError> {
        let app_id = validate_and_normalize_app_id(app_id).map_err(rpc_err_to_agent_err)?;
        let (root, _, _, registry) = self
            .handler
            .snapshot_context()
            .await
            .map_err(rpc_err_to_agent_err)?;
        let app = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .map_err(|e| AgentError::ToolExecution(format!("failed to read registry: {e}")))?
                .ok_or_else(|| AgentError::ToolExecution(format!("app '{app_id}' not found")))?
        };
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| AgentError::ToolExecution(e.to_string()))?;
        let is_real_sandbox = fs::symlink_metadata(&sandbox_dir)
            .map(|m| m.is_dir() && !is_reparse_or_symlink(&m))
            .unwrap_or(false);
        if !is_real_sandbox {
            return Err(AgentError::ToolExecution(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }

        if for_write_or_exec {
            if app.state == AppState::Uninstalling || self.handler.supervisor.is_deleting(&app_id) {
                return Err(AgentError::ToolExecution(format!(
                    "app '{app_id}' is currently uninstalling; write/exec is blocked"
                )));
            }
            let state_running = {
                let mut state = self.handler.state.lock().await;
                state.prune_dead_pids();
                state.running_apps.contains_key(&app_id)
            };
            if state_running || self.handler.supervisor.app_state_snapshot(&app_id).is_some() {
                return Err(AgentError::ToolExecution(format!(
                    "app '{app_id}' is currently running; call stop_app before modifying files or running commands"
                )));
            }
            if self.handler.jobs.has_active_job_for_app(&app_id) {
                return Err(AgentError::ToolExecution(format!(
                    "app '{app_id}' has an active onboarding job; wait for it to finish before modifying files or running commands"
                )));
            }
            if self.handler.companion.has_active_turn_for_app(&app_id) {
                return Err(AgentError::ToolExecution(format!(
                    "app '{app_id}' has an active Companion turn or maintenance operation; wait for it to finish before modifying files or running commands"
                )));
            }
        }

        let manifest = load_and_normalize_manifest(&sandbox_dir, &app_id)
            .unwrap_or_else(|_| placeholder_manifest(&app));
        let redactor = self
            .handler
            .supervisor
            .build_redactor_for_app(&root, &app_id);

        Ok(StudioAppSandboxTarget {
            app_id: app.id,
            app_name: app.name,
            app_state: app.state,
            sandbox_dir,
            manifest,
            extra_env: HashMap::new(),
            redactor,
        })
    }
}

impl DaemonHandler {
    pub(super) async fn handle_get_studio_assistant_session(&self) -> Result<Value, RpcError> {
        self.touch_activity().await;
        let snapshot = self.studio_assistant.snapshot();
        serde_json::to_value(snapshot).map_err(|e| {
            RpcError::internal(format!("failed to serialize studio assistant session: {e}"))
        })
    }

    pub(crate) async fn handle_send_studio_assistant_message(
        self: &Arc<Self>,
        params: Value,
    ) -> Result<Value, RpcError> {
        let prompt = required_non_empty_str(&params, "prompt")?.to_string();
        let focused_app_id = optional_trimmed_str(&params, "focused_app_id")?
            .map(|raw| validate_and_normalize_app_id(&raw))
            .transpose()?;
        let attach_diagnostics = optional_bool(&params, "attach_diagnostics")?.unwrap_or(false);
        let ui_language_override = optional_trimmed_str(&params, "ui_language")?;

        if self.studio_assistant.has_active_turn() {
            return Err(RpcError::invalid_request(
                "a Studio assistant turn is already running or cancelling",
            ));
        }

        // Hold `in_flight_host_ops` and the Disk Saver read gate across diagnostics
        // gathering and `start_turn` so shutdown / `set_fictil_root` / idle-exit cannot race in.
        let (root, settings, runtime_manager, registry, _host_guard) =
            self.begin_host_op().await?;
        let driver = self
            .supervisor
            .driver()
            .ok_or_else(|| RpcError::invalid_request("fictil_root is not configured"))?;

        let resolved = settings.ai.resolve_active();
        let api_key = if resolved.protocol.is_local_cli() {
            String::new()
        } else {
            SecretStore::get_secret(&root.secrets_path(), &resolved.secret_key_name)
                .map_err(|e| RpcError::internal(format!("failed to read AI API key: {e}")))?
                .unwrap_or_default()
        };
        let provider = build_provider_for_target(&resolved, api_key, settings.inherit_system_proxy)
            .map_err(|err| {
                RpcError::invalid_request(format!(
                    "AI provider is not configured; set an AI provider and API key in Settings first ({err})"
                ))
            })?;

        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let ui_language = ui_language_override.unwrap_or_else(|| match settings.language {
            UiLanguage::ZhCn => "zh-CN".to_string(),
            UiLanguage::En => "en".to_string(),
            UiLanguage::Auto => String::new(),
        });

        let host = Arc::new(DaemonHostActions {
            handler: Arc::clone(self),
        });
        let (focused_app_name, focused_app_diagnostics) = match focused_app_id.as_deref() {
            Some(app_id) => {
                let app_name = {
                    let guard = registry
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.get_app(app_id).ok().flatten().map(|r| r.name)
                };
                let diagnostics = if attach_diagnostics {
                    host.get_app_diagnostics(app_id, 80).await.ok()
                } else {
                    None
                };
                (app_name, diagnostics)
            }
            None => (None, None),
        };

        let redactor = build_global_redactor(&root);
        let snapshot = self
            .studio_assistant
            .start_turn(StartStudioTurnParams {
                settings,
                driver,
                git_exe,
                provider,
                host,
                redactor,
                prompt,
                focused_app_id,
                focused_app_name,
                focused_app_diagnostics,
                ui_language,
            })
            .map_err(RpcError::invalid_request)?;
        drop(_host_guard);

        self.touch_activity().await;
        serde_json::to_value(snapshot).map_err(|e| {
            RpcError::internal(format!("failed to serialize studio assistant session: {e}"))
        })
    }

    pub(super) async fn handle_respond_studio_assistant_approval(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let approval_id = required_non_empty_str(&params, "approval_id")?;
        let decision_val = params
            .get("decision")
            .cloned()
            .ok_or_else(|| RpcError::invalid_params("missing required field 'decision'"))?;
        let decision: ApprovalDecision = serde_json::from_value(decision_val)
            .map_err(|e| RpcError::invalid_params(format!("invalid approval decision: {e}")))?;
        self.studio_assistant
            .respond_approval(approval_id, decision)
            .map_err(RpcError::invalid_request)?;
        self.touch_activity().await;
        Ok(json!({ "ok": true }))
    }

    pub(super) async fn handle_cancel_studio_assistant_turn(&self) -> Result<Value, RpcError> {
        self.touch_activity().await;
        let snapshot = self.studio_assistant.cancel_turn();
        serde_json::to_value(snapshot).map_err(|e| {
            RpcError::internal(format!("failed to serialize studio assistant session: {e}"))
        })
    }

    pub(super) async fn handle_reset_studio_assistant_session(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let focused_app_id = optional_trimmed_str(&params, "focused_app_id")?
            .map(|raw| validate_and_normalize_app_id(&raw))
            .transpose()?;
        let snapshot = self
            .studio_assistant
            .reset_and_wait(focused_app_id, RESET_STUDIO_ASSISTANT_WAIT_TIMEOUT)
            .await
            .map_err(RpcError::internal)?;
        self.touch_activity().await;
        serde_json::to_value(snapshot).map_err(|e| {
            RpcError::internal(format!("failed to serialize studio assistant session: {e}"))
        })
    }
}

fn redact_json_strings(value: &mut Value, redact: &dyn Fn(&str) -> String) {
    match value {
        Value::String(s) => {
            *s = redact(s);
        }
        Value::Array(items) => {
            for item in items {
                redact_json_strings(item, redact);
            }
        }
        Value::Object(map) => {
            for val in map.values_mut() {
                redact_json_strings(val, redact);
            }
        }
        _ => {}
    }
}

fn rpc_err_to_agent_err(err: RpcError) -> AgentError {
    AgentError::ToolExecution(err.message)
}

fn extract_started_job_ref(val: &Value) -> Result<StudioStartedJobRef, AgentError> {
    let app_id = val
        .get("app_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| AgentError::ToolExecution("missing app_id in job start response".into()))?;
    let job_id = val
        .get("job_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| AgentError::ToolExecution("missing job_id in job start response".into()))?;
    Ok(StudioStartedJobRef { app_id, job_id })
}

fn placeholder_manifest(app: &AppRecord) -> FictilManifest {
    let mut manifest = FictilManifest::sample_web(&app.id, &app.name);
    manifest.kind = app.kind;
    manifest.runtimes = Default::default();
    manifest.required_secrets.clear();
    manifest.setup.clear();
    manifest.build = None;
    manifest.start = ManifestCommand {
        cmd: "node".into(),
        args: Vec::new(),
        cwd: Some(".".into()),
        env: BTreeMap::new(),
    };
    manifest.readiness = match app.kind {
        AppKind::Web | AppKind::Service => ReadinessSpec::Http {
            url: "http://127.0.0.1:{{PORT}}/".into(),
            timeout_sec: 15,
        },
        AppKind::NativeGui | AppKind::Cli => ReadinessSpec::Window { timeout_sec: 15 },
    };
    manifest.window = WindowSpec {
        width: 960,
        height: 640,
        title: app.name.clone(),
    };
    manifest.userdata_paths.clear();
    manifest.source = SourceMeta {
        source_type: "local".into(),
        url: None,
        imported_at: app.created_at.clone(),
    };
    manifest
}
