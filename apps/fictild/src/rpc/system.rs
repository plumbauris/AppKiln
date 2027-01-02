use crate::daemon::{
    DaemonHandler, DaemonState, FictilContext, InFlightGuard, SHUTDOWN_FLUSH_DELAY,
};
use crate::jobs::OnboardingJobSnapshot;
use crate::rpc::{
    has_any_fictil_icon_file, merge_json_object, optional_bool, optional_pid,
    optional_trimmed_str, parse_route_target, read_manifest_if_present, require_context,
    require_context_mut, required_non_empty_str, required_pid, required_str, settings_file_path,
    validate_and_normalize_app_id,
};
use crate::supervisor::{
    app_requires_backend, is_reparse_or_symlink, is_safe_file_within, redact_byok_token_patterns,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use fictil_agent::{
    list_builtin_templates, list_curated_recipes, ApprovalDecision, ApprovalRequest,
    InstallPlanDecision, OnboardingTrustMode,
};
use fictil_core::{
    normalize_download_dir, normalize_skipped_update_version, AiConfig, AiProviderKind, AppKind,
    AppState, FictilCoreError, FictilRoot, SecretStore, Settings, ThemeMode, WidgetLayer,
    WidgetRecord,
};
use fictil_gateway::GatewayServer;
use fictil_host::{
    ensure_app_icon, get_autostart_command_in_subkey, inspect_storage_usage,
    is_generated_fallback_icon, prune_disk_saver, restore_autostart_command_in_subkey,
    set_autostart_in_subkey, HostError, AUTOSTART_RUN_SUBKEY, AUTOSTART_VALUE_NAME,
};
use fictil_ipc::RpcError;
use fictil_sandbox::{RuntimeKind, WinUserlandSandbox};
use fictil_window::{
    sample_system_wallpaper_theme, warm_clay_fallback_tokens, BorderStyle, WallpaperThemeTokens,
    MAX_BORDER_WIDTH_PX, MIN_BORDER_WIDTH_PX,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

const MAX_PILL_ICON_BYTES: u64 = 256 * 1024;

#[derive(Clone, Debug, Serialize)]
struct ThemeTokensResponse {
    mode: ThemeMode,
    tokens: WallpaperThemeTokens,
}

#[derive(Clone, Debug, Serialize)]
struct PillAppEntry {
    id: String,
    name: String,
    state: AppState,
    kind: AppKind,
    running: bool,
    widget_active: bool,
    widget_layer: Option<WidgetLayer>,
    requires_backend: bool,
    icon_data_url: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
struct PillPendingApproval {
    source: &'static str,
    app_id: String,
    job_id: Option<String>,
    approval: ApprovalRequest,
}

#[derive(Clone, Debug, Serialize)]
struct PillSummary {
    fictil_root: Option<String>,
    apps: Vec<PillAppEntry>,
    active_jobs: Vec<OnboardingJobSnapshot>,
    pending_approvals: Vec<PillPendingApproval>,
    running_count: usize,
    pending_approval_count: usize,
    theme_mode: ThemeMode,
    pill_enabled: bool,
    pill_auto_hide: bool,
}

impl DaemonHandler {
    pub(super) async fn resolve_current_theme_tokens(
        &self,
        mode: ThemeMode,
    ) -> WallpaperThemeTokens {
        if mode == ThemeMode::WarmClay {
            return warm_clay_fallback_tokens();
        }
        let mut cache = self.theme_tokens_cache.lock().await;
        if let Some(cached) = cache.as_ref() {
            return cached.clone();
        }
        let sampled = tokio::task::spawn_blocking(sample_system_wallpaper_theme)
            .await
            .unwrap_or_else(|_| warm_clay_fallback_tokens());
        *cache = Some(sampled.clone());
        sampled
    }

    pub(super) async fn handle_update_settings(&self, params: Value) -> Result<Value, RpcError> {
        let (next, border_changed, download_dir_changed, theme_mode_changed) = {
            let mut state = self.state.lock().await;
            state.touch_activity();
            let patch = params.as_object().ok_or_else(|| {
                RpcError::invalid_params("update_settings params must be a JSON object")
            })?;
            let ctx = require_context_mut(&mut state)?;
            let prev_border = BorderStyle::new(
                ctx.settings.border_visible,
                ctx.settings.border_width_px,
            );
            let prev_download_dir = ctx.settings.download_dir.clone();
            let prev_theme_mode = ctx.settings.theme_mode;
            let mut merged = serde_json::to_value(&ctx.settings)
                .map_err(|e| RpcError::internal(format!("failed to serialize settings: {e}")))?;
            let legacy_ai_patch = patch
                .get("ai")
                .and_then(Value::as_object)
                .and_then(|ai_obj| parse_legacy_flat_ai_patch(ai_obj).transpose())
                .transpose()?;
            if legacy_ai_patch.is_some() {
                let mut non_ai_patch = patch.clone();
                non_ai_patch.remove("ai");
                merge_json_object(&mut merged, &non_ai_patch);
            } else {
                merge_json_object(&mut merged, patch);
            }
            let mut next: Settings = serde_json::from_value(merged).map_err(|e| {
                RpcError::invalid_params(format!("invalid settings payload: {e}"))
            })?;
            if let Some((provider, model, base_url)) = legacy_ai_patch {
                next.ai.apply_legacy_flat_patch(provider, model, base_url);
            }
            next.download_dir = normalize_download_dir(next.download_dir.as_deref())
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            next.skipped_update_version =
                normalize_skipped_update_version(next.skipped_update_version.as_deref())
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            next.border_width_px = next
                .border_width_px
                .clamp(MIN_BORDER_WIDTH_PX, MAX_BORDER_WIDTH_PX);
            next.pill_hotkey = next.pill_hotkey.trim().to_string();
            if patch.contains_key("pillHotkey") && next.pill_hotkey.is_empty() {
                return Err(RpcError::invalid_params("pillHotkey must not be empty"));
            }
            // Keep autostart_enabled strictly under set_autostart RPC so settings.json
            // never drifts out of sync with HKCU\...\Run\Fictil.
            next.autostart_enabled = ctx.settings.autostart_enabled;
            if patch.contains_key("ai") {
                next.ai
                    .normalize_and_validate()
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                // Design Ruling #1: only sync running OpenAI-compatible BYOK upstreams;
                // switching active provider to Anthropic or Gemini must not disrupt live apps.
                if !next.ai.providers.is_empty()
                    && next.ai.resolve_active().protocol == AiProviderKind::OpenAiCompatible
                {
                    self.supervisor
                        .sync_byok_upstreams(&ctx.root, &next)
                        .map_err(RpcError::invalid_params)?;
                }
            }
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
            let next_border = BorderStyle::new(next.border_visible, next.border_width_px);
            let download_dir_changed = prev_download_dir != next.download_dir;
            let theme_mode_changed = prev_theme_mode != next.theme_mode;
            state.touch_activity();
            (
                next,
                prev_border != next_border,
                download_dir_changed,
                theme_mode_changed,
            )
        };

        if border_changed {
            self.window_hub
                .broadcast_border_style(BorderStyle::new(next.border_visible, next.border_width_px));
        }
        if download_dir_changed {
            self.window_hub
                .broadcast_download_dir(next.download_dir.clone());
        }
        if theme_mode_changed && self.widget_host.has_active_widgets() {
            let tokens = self.resolve_current_theme_tokens(next.theme_mode).await;
            self.widget_host.set_theme_tokens(&tokens).await;
        }

        serde_json::to_value(next)
            .map_err(|e| RpcError::internal(format!("failed to serialize settings: {e}")))
    }

    pub(super) async fn handle_get_theme_tokens(&self) -> Result<Value, RpcError> {
        let mode = {
            let mut state = self.state.lock().await;
            state.touch_activity();
            state
                .context
                .as_ref()
                .map(|ctx| ctx.settings.theme_mode)
                .unwrap_or_default()
        };
        let tokens = if mode == ThemeMode::WarmClay {
            warm_clay_fallback_tokens()
        } else {
            let mut cache = self.theme_tokens_cache.lock().await;
            if let Some(cached) = cache.as_ref() {
                cached.clone()
            } else {
                let sampled = tokio::task::spawn_blocking(sample_system_wallpaper_theme)
                    .await
                    .map_err(|e| {
                        RpcError::internal(format!("wallpaper theme sampling task failed: {e}"))
                    })?;
                *cache = Some(sampled.clone());
                sampled
            }
        };
        serde_json::to_value(ThemeTokensResponse { mode, tokens })
            .map_err(|e| RpcError::internal(format!("failed to serialize theme tokens: {e}")))
    }

    pub(super) async fn handle_refresh_wallpaper_theme(&self) -> Result<Value, RpcError> {
        let mode = {
            let mut state = self.state.lock().await;
            state.touch_activity();
            state
                .context
                .as_ref()
                .map(|ctx| ctx.settings.theme_mode)
                .unwrap_or_default()
        };
        let mut cache = self.theme_tokens_cache.lock().await;
        let sampled = tokio::task::spawn_blocking(sample_system_wallpaper_theme)
            .await
            .map_err(|e| {
                RpcError::internal(format!("wallpaper theme refresh task failed: {e}"))
            })?;
        *cache = Some(sampled.clone());
        drop(cache);
        if self.widget_host.has_active_widgets() && mode != ThemeMode::WarmClay {
            self.widget_host.set_theme_tokens(&sampled).await;
        }
        serde_json::to_value(ThemeTokensResponse {
            mode,
            tokens: sampled,
        })
        .map_err(|e| RpcError::internal(format!("failed to serialize theme tokens: {e}")))
    }

    pub(super) async fn handle_get_pill_summary(&self) -> Result<Value, RpcError> {
        let (settings, running_set, ctx_info) = {
            let mut state = self.state.lock().await;
            state.prune_dead_pids();
            state.touch_activity();
            let mut running_set: HashSet<String> = state.running_apps.keys().cloned().collect();
            running_set.extend(self.supervisor.running_app_ids());
            let settings = state
                .context
                .as_ref()
                .map(|ctx| ctx.settings.clone())
                .unwrap_or_default();
            let ctx_info = state
                .context
                .as_ref()
                .map(|ctx| (ctx.root.clone(), Arc::clone(&ctx.registry)));
            (settings, running_set, ctx_info)
        };

        let active_jobs = self.jobs.list_active_jobs();
        let companion_approvals = self.companion.list_pending_approvals();
        let mut pending_approvals = Vec::new();
        for job in &active_jobs {
            if let Some(approval) = job.pending_approval.clone() {
                pending_approvals.push(PillPendingApproval {
                    source: "onboarding",
                    app_id: job.app_id.clone(),
                    job_id: Some(job.job_id.clone()),
                    approval,
                });
            }
        }
        for entry in companion_approvals {
            pending_approvals.push(PillPendingApproval {
                source: "companion",
                app_id: entry.app_id,
                job_id: None,
                approval: entry.approval,
            });
        }
        if let Some(approval) = self.studio_assistant.pending_approval() {
            pending_approvals.push(PillPendingApproval {
                source: "studio_assistant",
                app_id: approval.app_id.clone(),
                job_id: None,
                approval,
            });
        }

        let (fictil_root, apps) = match ctx_info {
            Some((root, registry)) => {
                let root_str = root.root().to_string_lossy().into_owned();
                let (records, widget_map) = {
                    let guard = registry
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let records = guard
                        .list_apps()
                        .map_err(|e| RpcError::internal(format!("failed to list apps: {e}")))?;
                    let widgets = guard.list_widgets().unwrap_or_default();
                    let map: HashMap<String, WidgetRecord> =
                        widgets.into_iter().map(|w| (w.app_id.clone(), w)).collect();
                    (records, map)
                };
                let running_for_build = running_set.clone();
                let active_widgets: HashSet<String> = self
                    .widget_host
                    .active_widget_ids()
                    .into_iter()
                    .collect();
                let upgrade_checked = Arc::clone(&self.icon_upgrade_checked);
                let entries = tokio::task::spawn_blocking(move || {
                    records
                        .into_iter()
                        .map(|rec| {
                            let sandbox_opt = root.try_sandbox_dir(&rec.id).ok();
                            let requires_backend = sandbox_opt
                                .as_ref()
                                .and_then(|sb| {
                                    read_manifest_if_present(sb)
                                        .map(|m| app_requires_backend(sb, &m, Some(rec.state)))
                                })
                                .unwrap_or(rec.kind != AppKind::Web);
                            let icon_data_url = sandbox_opt.and_then(|sb| {
                                let can_extract =
                                    matches!(rec.state, AppState::Draft | AppState::Installed);
                                if can_extract {
                                    if !has_any_fictil_icon_file(&sb) {
                                        let _ = ensure_app_icon(&sb, &rec.id, &rec.name, None);
                                    } else if fs::symlink_metadata(
                                        sb.join(".fictil").join("icon.png"),
                                    )
                                    .is_err()
                                    {
                                        let should_check = {
                                            let mut guard = upgrade_checked
                                                .lock()
                                                .unwrap_or_else(|p| p.into_inner());
                                            guard.insert(rec.id.clone())
                                        };
                                        if should_check && is_generated_fallback_icon(&sb, &rec.id)
                                        {
                                            let _ = ensure_app_icon(&sb, &rec.id, &rec.name, None);
                                        }
                                    }
                                }
                                read_safe_icon_data_url(&sb)
                            });
                            let running = running_for_build.contains(&rec.id);
                            let widget_active = active_widgets.contains(&rec.id);
                            let widget_layer = widget_map.get(&rec.id).map(|w| w.layer);
                            PillAppEntry {
                                id: rec.id,
                                name: rec.name,
                                state: rec.state,
                                kind: rec.kind,
                                running,
                                widget_active,
                                widget_layer,
                                requires_backend,
                                icon_data_url,
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .map_err(|e| RpcError::internal(format!("pill summary icon task failed: {e}")))?;
                (Some(root_str), entries)
            }
            None => (None, Vec::new()),
        };

        let summary = PillSummary {
            fictil_root,
            apps,
            active_jobs,
            running_count: running_set.len(),
            pending_approval_count: pending_approvals.len(),
            pending_approvals,
            theme_mode: settings.theme_mode,
            pill_enabled: settings.pill_enabled,
            pill_auto_hide: settings.pill_auto_hide,
        };
        serde_json::to_value(summary)
            .map_err(|e| RpcError::internal(format!("failed to serialize pill summary: {e}")))
    }

    pub(crate) async fn handle_set_autostart(&self, params: Value) -> Result<Value, RpcError> {
        let enabled = optional_bool(&params, "enabled")?
            .ok_or_else(|| RpcError::invalid_params("missing boolean field 'enabled'"))?;
        let studio_exe_override = optional_trimmed_str(&params, "studio_exe")?;

        let _autostart_guard = self.autostart_lock.lock().await;
        let _in_flight_guard = {
            let mut state = self.state.lock().await;
            if self.supervisor.is_shutting_down() || self.update_installing.load(Ordering::SeqCst) {
                return Err(RpcError::invalid_request("daemon is shutting down"));
            }
            state.touch_activity();
            let _ = require_context(&state)?;
            self.in_flight_host_ops.fetch_add(1, Ordering::SeqCst);
            InFlightGuard {
                counter: Arc::clone(&self.in_flight_host_ops),
            }
        };

        let studio_exe = if enabled {
            match studio_exe_override {
                Some(raw) => Some(PathBuf::from(raw)),
                None => Some(resolve_studio_exe()?),
            }
        } else {
            None
        };
        let subkey = self
            .autostart_subkey_override
            .clone()
            .unwrap_or_else(|| AUTOSTART_RUN_SUBKEY.to_string());

        let subkey_for_write = subkey.clone();
        let (prev_command, actual_enabled) = tokio::task::spawn_blocking(move || {
            let prev = get_autostart_command_in_subkey(&subkey_for_write, AUTOSTART_VALUE_NAME)?;
            let next_state = set_autostart_in_subkey(
                &subkey_for_write,
                AUTOSTART_VALUE_NAME,
                enabled,
                studio_exe.as_deref(),
            )?;
            Ok::<_, HostError>((prev, next_state))
        })
        .await
        .map_err(|e| RpcError::internal(format!("autostart task failed: {e}")))?
        .map_err(|e| match e {
            HostError::InvalidInput(msg) => RpcError::invalid_params(msg),
            other => RpcError::internal(format!("failed to update autostart registry: {other}")),
        })?;

        let save_result = {
            let mut state = self.state.lock().await;
            let ctx = require_context_mut(&mut state)?;
            let mut next = ctx.settings.clone();
            next.autostart_enabled = actual_enabled;
            let settings_path = settings_file_path(&ctx.root);
            match next.save(&settings_path) {
                Ok(()) => {
                    ctx.settings = next.clone();
                    *self
                        .settings_cache
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = next.clone();
                    self.supervisor.update_settings(next.clone());
                    state.touch_activity();
                    Ok(next)
                }
                Err(err) => Err(format!("failed to save settings.json: {err}")),
            }
        };

        let next = match save_result {
            Ok(next) => next,
            Err(save_err) => {
                // Best-effort rollback so HKCU\...\Run\Fictil never drifts from settings.json.
                let rb_subkey = subkey;
                let rb_res = tokio::task::spawn_blocking(move || {
                    restore_autostart_command_in_subkey(
                        &rb_subkey,
                        AUTOSTART_VALUE_NAME,
                        prev_command.as_deref(),
                    )
                })
                .await;
                match rb_res {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        eprintln!(
                            "fictild: failed to roll back autostart registry after settings save error: {err}"
                        );
                    }
                    Err(join_err) => {
                        eprintln!("fictild: autostart rollback task failed: {join_err}");
                    }
                }
                return Err(RpcError::internal(save_err));
            }
        };

        serde_json::to_value(next)
            .map_err(|e| RpcError::internal(format!("failed to serialize settings: {e}")))
    }

    pub(super) async fn handle_get_storage_usage(&self) -> Result<Value, RpcError> {
        let (root, _, _, _, _host_guard) = self.begin_host_op().await?;
        let breakdown = tokio::task::spawn_blocking(move || inspect_storage_usage(&root))
            .await
            .map_err(|e| RpcError::internal(format!("storage inspection task failed: {e}")))?
            .map_err(|e| RpcError::internal(format!("failed to inspect storage usage: {e}")))?;
        self.touch_activity().await;
        serde_json::to_value(breakdown)
            .map_err(|e| RpcError::internal(format!("failed to serialize storage usage: {e}")))
    }

    pub(crate) async fn handle_run_disk_saver(&self) -> Result<Value, RpcError> {
        let _prune_guard = self
            .disk_saver_lock
            .try_lock()
            .map_err(|_| RpcError::invalid_request("Disk Saver cleanup is already running"))?;
        let _ds_write = self.disk_saver_gate.try_write().map_err(|_| {
            RpcError::invalid_request(
                "cannot run Disk Saver while an app launch, import, host, runtime, Companion, or update download operation is active",
            )
        })?;

        let (root, settings, runtime_manager, _host_guard, running_set) = {
            let mut state = self.state.lock().await;
            if self.supervisor.is_shutting_down() || self.update_installing.load(Ordering::SeqCst) {
                return Err(RpcError::invalid_request("daemon is shutting down"));
            }
            if self.jobs.has_active_jobs() {
                return Err(RpcError::invalid_request(
                    "cannot run Disk Saver while an onboarding job is active",
                ));
            }
            if self.has_active_imports() {
                return Err(RpcError::invalid_request(
                    "cannot run Disk Saver while a source import is active",
                ));
            }
            if self.has_active_host_ops() {
                return Err(RpcError::invalid_request(
                    "cannot run Disk Saver while another host operation is active",
                ));
            }
            if self.companion.has_active_activity() {
                return Err(RpcError::invalid_request(
                    "cannot run Disk Saver while a Companion turn, rebuild, or maintenance operation is active",
                ));
            }
            if self.studio_assistant.has_active_turn() {
                return Err(RpcError::invalid_request(
                    "cannot run Disk Saver while a Studio assistant turn is active",
                ));
            }
            state.touch_activity();
            let ctx = require_context(&state)?;
            self.in_flight_host_ops.fetch_add(1, Ordering::SeqCst);
            let guard = InFlightGuard {
                counter: Arc::clone(&self.in_flight_host_ops),
            };
            let mut running_set: HashSet<String> =
                self.supervisor.running_app_ids().into_iter().collect();
            running_set.extend(state.running_apps.keys().cloned());
            (
                ctx.root.clone(),
                ctx.settings.clone(),
                ctx.runtime_manager.clone(),
                guard,
                running_set,
            )
        };
        let mut running_app_ids: Vec<String> = running_set.into_iter().collect();
        running_app_ids.sort();

        let mut report = tokio::task::spawn_blocking(move || {
            prune_disk_saver(&root, &runtime_manager, &settings, &running_app_ids)
        })
        .await
        .map_err(|e| RpcError::internal(format!("disk saver task failed: {e}")))?
        .map_err(|e| RpcError::internal(format!("failed to run Disk Saver: {e}")))?;

        for warning in &mut report.warnings {
            *warning = redact_byok_token_patterns(warning);
        }

        self.touch_activity().await;
        serde_json::to_value(report)
            .map_err(|e| RpcError::internal(format!("failed to serialize disk saver report: {e}")))
    }

    pub(super) async fn handle_ensure_runtime(&self, params: Value) -> Result<Value, RpcError> {
        let (_, settings, runtime_manager, _, _host_guard) = self.begin_host_op().await?;
        let raw_kind = required_non_empty_str(&params, "kind")?;
        let kind = parse_runtime_kind(raw_kind)?;
        let binary_path = runtime_manager
            .ensure_runtime_with_options(
                kind,
                settings.mirror_preset,
                &settings.mirror_config,
                settings.inherit_system_proxy,
                None,
            )
            .await
            .map_err(|e| RpcError::internal(format!("failed to ensure runtime '{kind}': {e}")))?;
        self.touch_activity().await;
        Ok(json!({
            "ok": true,
            "kind": kind.as_str(),
            "binary_path": binary_path.to_string_lossy(),
        }))
    }

    pub(super) fn handle_locked(
        &self,
        state: &mut DaemonState,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcError> {
        state.touch_activity();
        match method {
            "ping" => Ok(json!({
                "pong": true,
                "pid": std::process::id(),
            })),
            "get_status" => {
                state.prune_dead_pids();
                self.status_value(state)
            }
            "get_settings" => {
                let settings = state
                    .context
                    .as_ref()
                    .map(|ctx| ctx.settings.clone())
                    .unwrap_or_default();
                serde_json::to_value(settings)
                    .map_err(|e| RpcError::internal(format!("failed to serialize settings: {e}")))
            }
            "set_fictil_root" => {
                if self.jobs.has_active_jobs()
                    || self.supervisor.has_running_apps()
                    || self.widget_host.has_active_widgets()
                    || self.has_active_imports()
                    || self.has_active_host_ops()
                    || self.companion.has_active_sessions()
                    || self.studio_assistant.has_active_turn()
                    || self.updater.is_downloading()
                    || self.update_installing.load(Ordering::SeqCst)
                {
                    return Err(RpcError::invalid_request(
                        "cannot switch fictil_root while imports, host operations, onboarding jobs, Companion sessions, Studio assistant turns, update downloads, or managed apps are active",
                    ));
                }
                let root_str = required_non_empty_str(&params, "root")?;
                let fictil_root = FictilRoot::new(PathBuf::from(root_str))
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                let ctx = FictilContext::open(fictil_root).map_err(RpcError::internal)?;
                if !state.explicit_root {
                    if let Some(bootstrap_path) = &state.bootstrap_path {
                        FictilRoot::save_bootstrap(bootstrap_path, ctx.root.root()).map_err(
                            |e| {
                                RpcError::internal(format!("failed to persist bootstrap.json: {e}"))
                            },
                        )?;
                    }
                }
                *self
                    .settings_cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = ctx.settings.clone();
                self.supervisor.set_driver(Arc::new(WinUserlandSandbox::new(
                    ctx.root.clone(),
                    ctx.settings.clone(),
                )));
                self.updater.reset_for_root_change(&ctx.settings);
                state.context = Some(ctx);
                state.touch_activity();
                self.status_value(state)
            }
            "set_secret" => {
                let key = required_non_empty_str(&params, "key")?;
                let value = required_str(&params, "value")?;
                let ctx = require_context(state)?;
                SecretStore::set_secret(&ctx.root.secrets_path(), key, value).map_err(|e| match e {
                    FictilCoreError::InvalidSecretKey(msg) => RpcError::invalid_params(msg),
                    other => RpcError::internal(format!("failed to save secret: {other}")),
                })?;
                let active = ctx.settings.ai.resolve_active();
                if !ctx.settings.ai.providers.is_empty()
                    && active.protocol == AiProviderKind::OpenAiCompatible
                    && (matches!(
                        key.to_ascii_uppercase().as_str(),
                        "OPENAI_API_KEY" | "ANTHROPIC_API_KEY" | "GEMINI_API_KEY"
                    ) || key == active.secret_key_name)
                {
                    self.supervisor
                        .sync_byok_upstreams(&ctx.root, &ctx.settings)
                        .map_err(RpcError::internal)?;
                }
                Ok(json!({ "ok": true, "key": key }))
            }
            "delete_secret" => {
                let key = required_non_empty_str(&params, "key")?;
                let ctx = require_context(state)?;
                if !AiConfig::is_valid_provider_secret_key_for_delete(key) {
                    return Err(RpcError::invalid_params(format!(
                        "secret key '{key}' is not eligible for deletion; only unused AI_PROVIDER_KEY_* secrets may be deleted"
                    )));
                }
                if ctx.settings.ai.references_secret_key(key) {
                    return Err(RpcError::invalid_request(format!(
                        "secret key '{key}' is still referenced by a saved AI provider"
                    )));
                }
                SecretStore::delete_secret(&ctx.root.secrets_path(), key).map_err(|e| match e {
                    FictilCoreError::InvalidSecretKey(msg) => RpcError::invalid_params(msg),
                    other => RpcError::internal(format!("failed to delete secret: {other}")),
                })?;
                Ok(json!({ "ok": true, "key": key }))
            }
            "list_secret_keys" => {
                let ctx = require_context(state)?;
                let keys = SecretStore::list_keys(&ctx.root.secrets_path())
                    .map_err(|e| RpcError::internal(format!("failed to list secrets: {e}")))?;
                Ok(json!({ "keys": keys }))
            }
            "list_secret_hints" => {
                let ctx = require_context(state)?;
                let hints = SecretStore::list_key_hints(&ctx.root.secrets_path())
                    .map_err(|e| RpcError::internal(format!("failed to list secret hints: {e}")))?;
                Ok(json!({ "hints": hints }))
            }
            "runtime_status" => {
                let ctx = require_context(state)?;
                let runtimes = ctx.runtime_manager.status_all();
                Ok(json!({ "runtimes": runtimes }))
            }
            "list_apps" => {
                let ctx = require_context(state)?;
                let guard = ctx
                    .registry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let apps = guard
                    .list_apps()
                    .map_err(|e| RpcError::internal(format!("failed to list apps: {e}")))?;
                Ok(json!({ "apps": apps }))
            }
            "list_templates" => Ok(json!({ "templates": list_builtin_templates() })),
            "list_recipes" => Ok(json!({ "recipes": list_curated_recipes() })),
            "get_onboarding_job" => {
                let job_id = required_non_empty_str(&params, "job_id")?;
                let snapshot = self.jobs.get_job(job_id).ok_or_else(|| {
                    RpcError::invalid_request(format!("onboarding job not found: {job_id}"))
                })?;
                serde_json::to_value(snapshot)
                    .map_err(|e| RpcError::internal(format!("failed to serialize job: {e}")))
            }
            "respond_approval" => {
                let job_id = required_non_empty_str(&params, "job_id")?;
                let approval_id = required_non_empty_str(&params, "approval_id")?;
                let decision_val = params.get("decision").cloned().ok_or_else(|| {
                    RpcError::invalid_params("missing required field 'decision'")
                })?;
                let decision: ApprovalDecision =
                    serde_json::from_value(decision_val).map_err(|e| {
                        RpcError::invalid_params(format!("invalid approval decision: {e}"))
                    })?;
                self.jobs
                    .respond_approval(job_id, approval_id, decision)
                    .map_err(RpcError::invalid_request)?;
                Ok(json!({ "ok": true }))
            }
            "submit_install_plan" => {
                let job_id = required_non_empty_str(&params, "job_id")?;
                let mode_val = params.get("mode").cloned().ok_or_else(|| {
                    RpcError::invalid_params("missing required field 'mode'")
                })?;
                let mode: OnboardingTrustMode = serde_json::from_value(mode_val).map_err(|e| {
                    RpcError::invalid_params(format!("invalid install trust mode: {e}"))
                })?;
                self.jobs
                    .submit_install_plan(job_id, InstallPlanDecision { mode })
                    .map_err(RpcError::invalid_request)?;
                Ok(json!({ "ok": true }))
            }
            "cancel_onboarding" => {
                let job_id = required_non_empty_str(&params, "job_id")?;
                self.jobs
                    .cancel_job(job_id)
                    .map_err(RpcError::invalid_request)?;
                Ok(json!({ "ok": true }))
            }
            "register_route" => {
                let raw_app_id = required_non_empty_str(&params, "app_id")?;
                let app_id = validate_and_normalize_app_id(raw_app_id)?;
                let target = parse_route_target(&params)?;
                self.gateway
                    .set_route(&app_id, target)
                    .map_err(RpcError::internal)?;
                Ok(json!({
                    "app_id": app_id,
                    "origin": GatewayServer::app_origin(&app_id),
                    "pac_url": self.gateway.pac_url(),
                }))
            }
            "register_client" => {
                let client_id = required_non_empty_str(&params, "client_id")?;
                let pid = optional_pid(&params, "pid")?;
                state.active_clients.insert(client_id.to_string(), pid);
                state.touch_activity();
                Ok(json!({
                    "client_id": client_id,
                    "pid": pid,
                    "active_clients": state.active_clients.len(),
                }))
            }
            "unregister_client" => {
                let client_id = required_non_empty_str(&params, "client_id")?;
                state.active_clients.remove(client_id);
                state.touch_activity();
                Ok(json!({
                    "client_id": client_id,
                    "active_clients": state.active_clients.len(),
                }))
            }
            "register_running_app" => {
                let _ds_read = self.disk_saver_gate.try_read().map_err(|_| {
                    RpcError::invalid_request(
                        "Disk Saver cleanup is currently running; retry shortly",
                    )
                })?;
                let raw_app_id = required_non_empty_str(&params, "app_id")?;
                let app_id = validate_and_normalize_app_id(raw_app_id)?;
                let pid = required_pid(&params, "pid")?;
                state
                    .running_apps
                    .entry(app_id.clone())
                    .or_default()
                    .insert(pid);
                state.touch_activity();
                let mut running_apps: Vec<String> = state.running_apps.keys().cloned().collect();
                running_apps.sort();
                Ok(json!({
                    "app_id": app_id,
                    "pid": pid,
                    "running_apps": running_apps,
                }))
            }
            "shutdown" => {
                // Cancel slightly after returning so IpcServer can flush the JSON-RPC
                // response before tearing down active pipe writes.
                let token = self.shutdown.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(SHUTDOWN_FLUSH_DELAY).await;
                    token.cancel();
                });
                Ok(json!({
                    "shutting_down": true,
                    "pid": std::process::id(),
                }))
            }
            other => Err(RpcError::method_not_found(other)),
        }
    }
}

type LegacyFlatAiPatch = (Option<AiProviderKind>, Option<String>, Option<Option<String>>);

fn parse_legacy_flat_ai_patch(
    ai_obj: &serde_json::Map<String, Value>,
) -> Result<Option<LegacyFlatAiPatch>, RpcError> {
    let has_flat = ai_obj.contains_key("provider")
        || ai_obj.contains_key("model")
        || ai_obj.contains_key("baseUrl");
    let has_catalog = ai_obj.contains_key("providers")
        || ai_obj.contains_key("activeProviderId")
        || ai_obj.contains_key("activeModelId");
    if !has_flat || has_catalog {
        return Ok(None);
    }

    let provider = match ai_obj.get("provider") {
        None | Some(Value::Null) => None,
        Some(val) => Some(serde_json::from_value::<AiProviderKind>(val.clone()).map_err(|e| {
            RpcError::invalid_params(format!("invalid ai.provider value: {e}"))
        })?),
    };
    let model = match ai_obj.get("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(RpcError::invalid_params(
                "field 'ai.model' must be a string",
            ));
        }
    };
    let base_url = match ai_obj.get("baseUrl") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s.clone())),
        Some(_) => {
            return Err(RpcError::invalid_params(
                "field 'ai.baseUrl' must be a string or null",
            ));
        }
    };

    Ok(Some((provider, model, base_url)))
}

pub(crate) fn parse_runtime_kind(raw: &str) -> Result<RuntimeKind, RpcError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "uv" => Ok(RuntimeKind::Uv),
        "node" => Ok(RuntimeKind::Node),
        "pnpm" => Ok(RuntimeKind::Pnpm),
        "mingit" | "min_git" | "git" => Ok(RuntimeKind::MinGit),
        other => Err(RpcError::invalid_params(format!(
            "unsupported runtime kind '{other}'; expected 'uv', 'node', 'pnpm', or 'mingit'"
        ))),
    }
}

fn resolve_studio_exe() -> Result<PathBuf, RpcError> {
    let exe = std::env::current_exe()
        .map_err(|e| RpcError::internal(format!("failed to locate fictild executable: {e}")))?
        .with_file_name("fictil-studio.exe");
    if !exe.is_file() {
        return Err(RpcError::internal(format!(
            "fictil-studio.exe not found next to fictild ({})",
            exe.display()
        )));
    }
    Ok(exe)
}

fn read_safe_icon_bytes(sandbox_dir: &Path, candidate: &Path) -> Option<Vec<u8>> {
    if !is_safe_file_within(sandbox_dir, candidate) {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(candidate).ok()?;
    let meta = file.metadata().ok()?;
    if is_reparse_or_symlink(&meta)
        || !meta.is_file()
        || meta.len() == 0
        || meta.len() > MAX_PILL_ICON_BYTES
    {
        return None;
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_PILL_ICON_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.is_empty() || buf.len() as u64 > MAX_PILL_ICON_BYTES {
        return None;
    }
    Some(buf)
}

fn read_safe_icon_data_url(sandbox_dir: &Path) -> Option<String> {
    let fictil_dir = sandbox_dir.join(".fictil");
    for (filename, mime) in [("icon.png", "image/png"), ("icon.ico", "image/x-icon")] {
        let candidate = fictil_dir.join(filename);
        if let Some(bytes) = read_safe_icon_bytes(sandbox_dir, &candidate) {
            return Some(format!(
                "data:{mime};base64,{}",
                BASE64_STANDARD.encode(&bytes)
            ));
        }
    }
    None
}
