use crate::daemon::DaemonHandler;
use crate::rpc::{optional_bool, require_context, required_non_empty_str};
use fictil_host::inspect_pe_file;
use fictil_ipc::RpcError;
use fictil_sandbox::{SandboxError, ToolchainManager};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

impl DaemonHandler {
    pub(super) async fn handle_list_toolchains(&self) -> Result<Value, RpcError> {
        let root = {
            let mut state = self.state.lock().await;
            state.touch_activity();
            require_context(&state)?.root.clone()
        };
        let toolchains = tokio::task::spawn_blocking(move || {
            let mgr = ToolchainManager::default_windows_x64(root);
            mgr.status_all()
        })
        .await
        .map_err(|e| RpcError::internal(format!("failed to inspect toolchains: {e}")))?;
        Ok(json!({ "toolchains": toolchains }))
    }

    pub(super) async fn handle_ensure_toolchain(&self, params: Value) -> Result<Value, RpcError> {
        let _ds_read = self.disk_saver_gate.try_read().map_err(|_| {
            RpcError::invalid_request("Disk Saver cleanup is currently running; retry shortly")
        })?;
        let id = required_non_empty_str(&params, "id")?.to_string();
        let license_accepted = optional_bool(&params, "license_accepted")?.unwrap_or(false);

        let (root, settings) = {
            let mut state = self.state.lock().await;
            if self.supervisor.is_shutting_down() || self.update_installing.load(Ordering::SeqCst) {
                return Err(RpcError::invalid_request("daemon is shutting down"));
            }
            state.touch_activity();
            let ctx = require_context(&state)?;
            (ctx.root.clone(), ctx.settings.clone())
        };

        let mgr = ToolchainManager::default_windows_x64(root.clone());
        let binary_path = mgr
            .ensure_toolchain(
                &id,
                settings.mirror_preset,
                &settings.mirror_config,
                settings.inherit_system_proxy,
                license_accepted,
                None,
            )
            .await
            .map_err(|err| match err {
                SandboxError::InvalidConfig(msg) => RpcError::invalid_params(msg),
                other => RpcError::internal(other.to_string()),
            })?;

        let id_clone = id.clone();
        let status = tokio::task::spawn_blocking(move || {
            let m = ToolchainManager::default_windows_x64(root);
            m.status_all()
                .into_iter()
                .find(|s| s.id.eq_ignore_ascii_case(&id_clone))
                .ok_or_else(|| SandboxError::InvalidConfig(format!("unknown toolchain: {id_clone}")))
        })
        .await
        .map_err(|e| RpcError::internal(format!("failed to query toolchain status: {e}")))?
        .map_err(|e| RpcError::internal(e.to_string()))?;

        self.touch_activity().await;
        Ok(json!({
            "ok": true,
            "id": status.id,
            "binaryPath": binary_path.to_string_lossy(),
            "status": status,
        }))
    }

    pub(super) async fn handle_uninstall_toolchain(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let _ds_read = self.disk_saver_gate.try_read().map_err(|_| {
            RpcError::invalid_request("Disk Saver cleanup is currently running; retry shortly")
        })?;
        let id = required_non_empty_str(&params, "id")?.to_string();
        let clear_cache = optional_bool(&params, "clear_cache")?.unwrap_or(false);

        let root = {
            let mut state = self.state.lock().await;
            if self.supervisor.is_shutting_down() || self.update_installing.load(Ordering::SeqCst) {
                return Err(RpcError::invalid_request("daemon is shutting down"));
            }
            state.touch_activity();
            require_context(&state)?.root.clone()
        };

        let mgr = ToolchainManager::default_windows_x64(root.clone());
        let reclaimed_bytes = mgr
            .uninstall_toolchain(&id, clear_cache)
            .await
            .map_err(|err| match err {
                SandboxError::InvalidConfig(msg) => RpcError::invalid_params(msg),
                other => RpcError::internal(other.to_string()),
            })?;

        let id_clone = id.clone();
        let status = tokio::task::spawn_blocking(move || {
            let m = ToolchainManager::default_windows_x64(root);
            m.status_all()
                .into_iter()
                .find(|s| s.id.eq_ignore_ascii_case(&id_clone))
                .ok_or_else(|| SandboxError::InvalidConfig(format!("unknown toolchain: {id_clone}")))
        })
        .await
        .map_err(|e| RpcError::internal(format!("failed to query toolchain status: {e}")))?
        .map_err(|e| RpcError::internal(e.to_string()))?;

        self.touch_activity().await;
        Ok(json!({
            "ok": true,
            "id": status.id,
            "reclaimedBytes": reclaimed_bytes,
            "status": status,
        }))
    }

    pub(super) async fn handle_inspect_portable_exe(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let path_str = required_non_empty_str(&params, "path")?.to_string();
        self.touch_activity().await;

        let path = PathBuf::from(&path_str);
        let metadata = tokio::task::spawn_blocking(move || inspect_pe_file(&path))
            .await
            .map_err(|e| RpcError::internal(format!("PE inspection task failed: {e}")))?
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;

        Ok(json!({ "metadata": metadata }))
    }
}
