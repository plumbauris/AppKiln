mod ai;
mod apps;
mod assistant;
mod companion;
mod ecosystem;
pub(crate) mod security;
mod system;
mod toolchains;
mod triggers;
mod updater;
mod widgets;

#[cfg(test)]
pub(crate) use apps::parse_import_source;
#[cfg(test)]
pub(crate) use assistant::DaemonHostActions;
#[cfg(test)]
pub(crate) use system::parse_runtime_kind;

use crate::daemon::{DaemonHandler, DaemonState, FictilContext};
use crate::supervisor::{is_reparse_or_symlink, is_safe_file_within};
use fictil_agent::{build_provider_for_target, LlmProvider};
use fictil_core::{FictilManifest, FictilRoot, SecretRedactor, SecretStore, Settings};
use fictil_gateway::UpstreamTarget;
use fictil_ipc::RpcError;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const DELETE_DIR_MAX_RETRIES: usize = 10;
const DELETE_DIR_RETRY_DELAY: Duration = Duration::from_millis(100);

impl DaemonHandler {
    pub(crate) async fn dispatch(
        self: &Arc<Self>,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcError> {
        match method {
            "import_source" => self.handle_import_source(params).await,
            "retry_onboarding" => self.handle_retry_onboarding(params).await,
            "submit_app_secrets" => self.handle_submit_app_secrets(params).await,
            "launch_app" => self.handle_launch_app(params).await,
            "stop_app" => self.handle_stop_app(params).await,
            "update_settings" => self.handle_update_settings(params).await,
            "get_update_state" => self.handle_get_update_state().await,
            "check_for_updates" => self.handle_check_for_updates(params).await,
            "download_update" => self.handle_download_update().await,
            "cancel_update_download" => self.handle_cancel_update_download().await,
            "install_downloaded_update" => self.handle_install_downloaded_update(params).await,
            "skip_update_version" => self.handle_skip_update_version(params).await,
            "get_theme_tokens" => self.handle_get_theme_tokens().await,
            "refresh_wallpaper_theme" => self.handle_refresh_wallpaper_theme().await,
            "get_pill_summary" => self.handle_get_pill_summary().await,
            "set_autostart" => self.handle_set_autostart(params).await,
            "get_app_logs" => self.handle_get_app_logs(params).await,
            "get_app_secret_status" => self.handle_get_app_secret_status(params).await,
            "revoke_byok_proxy" => self.handle_revoke_byok_proxy(params).await,
            "fetch_provider_models" => self.handle_fetch_provider_models(params).await,
            "detect_local_clis" => self.handle_detect_local_clis(params).await,
            "delete_app" => self.handle_delete_app(params).await,
            "install_app" => self.handle_install_app(params).await,
            "update_app_shortcuts" => self.handle_update_app_shortcuts(params).await,
            "uninstall_app" => self.handle_uninstall_app(params).await,
            "get_storage_usage" => self.handle_get_storage_usage().await,
            "run_disk_saver" => self.handle_run_disk_saver().await,
            "ensure_runtime" => self.handle_ensure_runtime(params).await,
            "register_runner_control" => self.handle_register_runner_control(params).await,
            "unregister_runner_control" => self.handle_unregister_runner_control(params).await,
            "report_runner_event" => self.handle_report_runner_event(params).await,
            "poll_companion_requests" => self.handle_poll_companion_requests().await,
            "get_app_window_bounds" => self.handle_get_app_window_bounds(params).await,
            "capture_app_screenshot" => self.handle_capture_app_screenshot(params).await,
            "set_element_pick_mode" => self.handle_set_element_pick_mode(params).await,
            "get_app_browser_errors" => self.handle_get_app_browser_errors(params).await,
            "open_companion_session" => self.handle_open_companion_session(params).await,
            "close_companion_session" => self.handle_close_companion_session(params).await,
            "get_companion_session" => self.handle_get_companion_session(params).await,
            "send_companion_message" => self.handle_send_companion_message(params).await,
            "respond_companion_approval" => self.handle_respond_companion_approval(params).await,
            "cancel_companion_turn" => self.handle_cancel_companion_turn(params).await,
            "get_studio_assistant_session" => self.handle_get_studio_assistant_session().await,
            "send_studio_assistant_message" => {
                self.handle_send_studio_assistant_message(params).await
            }
            "respond_studio_assistant_approval" => {
                self.handle_respond_studio_assistant_approval(params).await
            }
            "cancel_studio_assistant_turn" => self.handle_cancel_studio_assistant_turn().await,
            "reset_studio_assistant_session" => {
                self.handle_reset_studio_assistant_session(params).await
            }
            "trigger_app_rebuild" => self.handle_trigger_app_rebuild(params).await,
            "list_app_snapshots" => self.handle_list_app_snapshots(params).await,
            "rollback_app_snapshot" => self.handle_rollback_app_snapshot(params).await,
            "list_widgets" => self.handle_list_widgets().await,
            "enable_widget" => self.handle_enable_widget(params).await,
            "disable_widget" => self.handle_disable_widget(params).await,
            "update_widget_layout" => self.handle_update_widget_layout(params).await,
            "set_widget_layer" => self.handle_set_widget_layer(params).await,
            "set_widget_locked" => self.handle_set_widget_locked(params).await,
            "open_widget_companion" => self.handle_open_widget_companion(params).await,
            "get_app_permissions" => self.handle_get_app_permissions(params).await,
            "update_app_permissions" => self.handle_update_app_permissions(params).await,
            "grant_app_folder" => self.handle_grant_app_folder(params).await,
            "revoke_app_folder" => self.handle_revoke_app_folder(params).await,
            "list_network_audit_events" => self.handle_list_network_audit_events(params).await,
            "poll_network_alerts" => self.handle_poll_network_alerts(params).await,
            "resolve_network_alert" => self.handle_resolve_network_alert(params).await,
            "run_security_audit" => self.handle_run_security_audit(params).await,
            "get_guard_status" => self.handle_get_guard_status().await,
            "install_fictil_guard" => self.handle_install_fictil_guard().await,
            "uninstall_fictil_guard" => self.handle_uninstall_fictil_guard().await,
            "list_toolchains" => self.handle_list_toolchains().await,
            "ensure_toolchain" => self.handle_ensure_toolchain(params).await,
            "uninstall_toolchain" => self.handle_uninstall_toolchain(params).await,
            "inspect_portable_exe" => self.handle_inspect_portable_exe(params).await,
            "match_triggers" => self.handle_match_triggers(params).await,
            "invoke_trigger" => self.handle_invoke_trigger(params).await,
            "export_fictil_package" => self.handle_export_fictil_package(params).await,
            "inspect_fictil_package" => self.handle_inspect_fictil_package(params).await,
            "sync_app_upstream" => self.handle_sync_app_upstream(params).await,
            "create_app_from_prompt" => self.handle_create_app_from_prompt(params).await,
            _ => {
                let mut state = self.state.lock().await;
                let res = self.handle_locked(&mut state, method, params);
                if method == "set_fictil_root" && res.is_ok() {
                    drop(state);
                    self.ensure_auto_check_scheduler();
                    self.spawn_widget_auto_restore();
                }
                res
            }
        }
    }
}

pub(crate) fn settings_file_path(root: &FictilRoot) -> PathBuf {
    root.config_dir().join("settings.json")
}

pub(crate) fn require_context(state: &DaemonState) -> Result<&FictilContext, RpcError> {
    state
        .context
        .as_ref()
        .ok_or_else(|| RpcError::invalid_request("fictil_root is not configured"))
}

pub(super) fn require_context_mut(state: &mut DaemonState) -> Result<&mut FictilContext, RpcError> {
    state
        .context
        .as_mut()
        .ok_or_else(|| RpcError::invalid_request("fictil_root is not configured"))
}

pub(super) fn build_global_redactor(root: &FictilRoot) -> SecretRedactor {
    let mut secrets = Vec::new();
    if let Ok(global_map) = SecretStore::load_all(&root.secrets_path()) {
        secrets.extend(global_map.into_values());
    }
    SecretRedactor::new(secrets)
}

pub(super) fn build_optional_provider(
    root: &FictilRoot,
    settings: &Settings,
) -> Option<Arc<dyn LlmProvider>> {
    let resolved = settings.ai.resolve_active();
    let api_key = if resolved.protocol.is_local_cli() {
        String::new()
    } else {
        SecretStore::get_secret(&root.secrets_path(), &resolved.secret_key_name)
            .ok()
            .flatten()
            .unwrap_or_default()
    };
    build_provider_for_target(&resolved, api_key, settings.inherit_system_proxy).ok()
}

pub(super) fn read_manifest_if_present(sandbox_dir: &Path) -> Option<FictilManifest> {
    let sandbox_manifest = sandbox_dir.join("fictil.manifest.json");
    if is_safe_file_within(sandbox_dir, &sandbox_manifest) {
        if let Ok(m) = FictilManifest::load(&sandbox_manifest) {
            return Some(m);
        }
    }
    let workspace_manifest = sandbox_dir.join("workspace").join("fictil.manifest.json");
    if is_safe_file_within(sandbox_dir, &workspace_manifest) {
        return FictilManifest::load(&workspace_manifest).ok();
    }
    None
}

pub(super) fn has_any_fictil_icon_file(sandbox_dir: &Path) -> bool {
    let fictil_dir = sandbox_dir.join(".fictil");
    fs::symlink_metadata(fictil_dir.join("icon.png")).is_ok()
        || fs::symlink_metadata(fictil_dir.join("icon.ico")).is_ok()
}

pub(super) fn remove_reparse_point_only(path: &Path, meta: &fs::Metadata) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
        if meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0 {
            return fs::remove_dir(path);
        }
        fs::remove_file(path)
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        fs::remove_file(path)
    }
}

pub(super) fn remove_dir_all_with_retry(dir: &Path) -> std::io::Result<()> {
    let mut last_err = None;
    for attempt in 0..DELETE_DIR_MAX_RETRIES {
        let meta = match fs::symlink_metadata(dir) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                if attempt + 1 < DELETE_DIR_MAX_RETRIES {
                    std::thread::sleep(DELETE_DIR_RETRY_DELAY);
                }
                continue;
            }
        };
        let remove_res = if is_reparse_or_symlink(&meta) {
            remove_reparse_point_only(dir, &meta)
        } else {
            clear_readonly_recursive(dir);
            fs::remove_dir_all(dir)
        };
        match remove_res {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                if attempt + 1 < DELETE_DIR_MAX_RETRIES {
                    std::thread::sleep(DELETE_DIR_RETRY_DELAY);
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("failed to remove sandbox directory")))
}

pub(super) fn clear_readonly_recursive(dir: &Path) {
    let Ok(root_meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if is_reparse_or_symlink(&root_meta) || !root_meta.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            let mut perms = meta.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                let _ = fs::set_permissions(&path, perms);
            }
            if meta.is_dir() {
                clear_readonly_recursive(&path);
            }
        }
    }
}

pub(super) fn dir_size_no_follow(root: &Path) -> u64 {
    let Ok(root_meta) = fs::symlink_metadata(root) else {
        return 0;
    };
    if is_reparse_or_symlink(&root_meta) {
        return 0;
    }
    if root_meta.is_file() {
        return root_meta.len();
    }
    if !root_meta.is_dir() {
        return 0;
    }

    let mut total = 0u64;
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

pub(super) fn required_str<'a>(params: &'a Value, field: &str) -> Result<&'a str, RpcError> {
    params
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params(format!("missing or invalid string field '{field}'")))
}

pub(super) fn required_non_empty_str<'a>(
    params: &'a Value,
    field: &str,
) -> Result<&'a str, RpcError> {
    let val = required_str(params, field)?.trim();
    if val.is_empty() {
        return Err(RpcError::invalid_params(format!(
            "field '{field}' must not be empty"
        )));
    }
    Ok(val)
}

pub(super) fn optional_trimmed_str(params: &Value, field: &str) -> Result<Option<String>, RpcError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        Some(_) => Err(RpcError::invalid_params(format!(
            "field '{field}' must be a string"
        ))),
    }
}

pub(super) fn optional_trimmed_str_alias(
    params: &Value,
    primary: &str,
    alias: &str,
) -> Result<Option<String>, RpcError> {
    if params.get(primary).is_some_and(|v| !v.is_null()) {
        optional_trimmed_str(params, primary)
    } else {
        optional_trimmed_str(params, alias)
    }
}

pub(super) fn optional_bool(params: &Value, field: &str) -> Result<Option<bool>, RpcError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(RpcError::invalid_params(format!(
            "field '{field}' must be a boolean"
        ))),
    }
}

pub(super) fn optional_usize(params: &Value, field: &str) -> Result<Option<usize>, RpcError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| {
                RpcError::invalid_params(format!("field '{field}' must be a non-negative integer"))
            }),
        Some(_) => Err(RpcError::invalid_params(format!(
            "field '{field}' must be a non-negative integer"
        ))),
    }
}

pub(super) fn optional_i32(params: &Value, field: &str) -> Result<Option<i32>, RpcError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| {
                RpcError::invalid_params(format!("field '{field}' must be a 32-bit integer"))
            }),
        Some(_) => Err(RpcError::invalid_params(format!(
            "field '{field}' must be a 32-bit integer"
        ))),
    }
}

pub(super) fn optional_u32(params: &Value, field: &str) -> Result<Option<u32>, RpcError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| {
                RpcError::invalid_params(format!("field '{field}' must be a non-negative integer"))
            }),
        Some(_) => Err(RpcError::invalid_params(format!(
            "field '{field}' must be a non-negative integer"
        ))),
    }
}

pub(super) fn optional_f64(params: &Value, field: &str) -> Result<Option<f64>, RpcError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_f64()
            .filter(|v| v.is_finite())
            .map(Some)
            .ok_or_else(|| {
                RpcError::invalid_params(format!("field '{field}' must be a finite number"))
            }),
        Some(_) => Err(RpcError::invalid_params(format!(
            "field '{field}' must be a finite number"
        ))),
    }
}

pub(super) fn parse_string_map(
    params: &Value,
    field: &str,
) -> Result<HashMap<String, String>, RpcError> {
    let Some(val) = params.get(field) else {
        return Ok(HashMap::new());
    };
    if val.is_null() {
        return Ok(HashMap::new());
    }
    let obj = val.as_object().ok_or_else(|| {
        RpcError::invalid_params(format!("field '{field}' must be a JSON object"))
    })?;
    let mut map = HashMap::with_capacity(obj.len());
    for (k, v) in obj {
        let s = v.as_str().ok_or_else(|| {
            RpcError::invalid_params(format!("value for '{field}.{k}' must be a string"))
        })?;
        map.insert(k.clone(), s.to_string());
    }
    Ok(map)
}

pub(crate) fn optional_pid(params: &Value, field: &str) -> Result<Option<u32>, RpcError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => required_pid(params, field).map(Some),
    }
}

pub(crate) fn required_pid(params: &Value, field: &str) -> Result<u32, RpcError> {
    let raw = params
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            RpcError::invalid_params(format!("field '{field}' must be a positive integer PID"))
        })?;
    let pid = u32::try_from(raw)
        .ok()
        .filter(|&v| v > 0)
        .ok_or_else(|| {
            RpcError::invalid_params(format!("field '{field}' must be a valid non-zero PID"))
        })?;
    Ok(pid)
}

pub(crate) fn validate_and_normalize_app_id(raw: &str) -> Result<String, RpcError> {
    let normalized = raw.trim().to_ascii_lowercase();
    fictil_core::validate_app_id(&normalized)
        .map_err(|e| RpcError::invalid_params(e.to_string()))?;
    Ok(normalized)
}

pub(super) fn parse_route_target(params: &Value) -> Result<UpstreamTarget, RpcError> {
    let port_val = params.get("port").filter(|v| !v.is_null());
    let static_val = params.get("static_dir").filter(|v| !v.is_null());

    match (port_val, static_val) {
        (Some(p), None) => {
            let port_u64 = p.as_u64().ok_or_else(|| {
                RpcError::invalid_params("field 'port' must be an integer between 1 and 65535")
            })?;
            let port = u16::try_from(port_u64).map_err(|_| {
                RpcError::invalid_params("field 'port' must be between 1 and 65535")
            })?;
            if port == 0 {
                return Err(RpcError::invalid_params(
                    "field 'port' must be greater than 0",
                ));
            }
            Ok(UpstreamTarget::HttpBackend { port })
        }
        (None, Some(s)) => {
            let dir = s
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| {
                    RpcError::invalid_params("field 'static_dir' must be a non-empty string")
                })?;
            Ok(UpstreamTarget::StaticDir {
                path: PathBuf::from(dir),
            })
        }
        (Some(_), Some(_)) => Err(RpcError::invalid_params(
            "provide either 'port' or 'static_dir', not both",
        )),
        (None, None) => Err(RpcError::invalid_params(
            "provide either 'port' or 'static_dir'",
        )),
    }
}

pub(super) fn merge_json_object(target: &mut Value, patch: &serde_json::Map<String, Value>) {
    let Some(target_map) = target.as_object_mut() else {
        *target = Value::Object(patch.clone());
        return;
    };
    for (key, value) in patch {
        match (target_map.get_mut(key), value) {
            (Some(existing @ Value::Object(_)), Value::Object(nested)) => {
                merge_json_object(existing, nested);
            }
            _ => {
                target_map.insert(key.clone(), value.clone());
            }
        }
    }
}
