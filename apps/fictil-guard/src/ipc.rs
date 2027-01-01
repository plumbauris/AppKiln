use crate::wfp::{GuardPolicyRule, WfpBackend, FICTIL_GUARD_SERVICE_NAME};
use async_trait::async_trait;
use fictil_ipc::{RpcError, RpcHandler};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// Builds the Named Pipe SDDL for `FictilGuard`.
///
/// Crucially omits `WD` (Everyone) and `AC` (`ALL APPLICATION PACKAGES`), so
/// sandboxed AppContainer processes are kernel-rejected if they attempt to
/// connect to `FictilGuard` and weaken their own WFP policy.
pub fn build_guard_pipe_sddl(allow_user_sid: Option<&str>) -> String {
    match allow_user_sid.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sid) => format!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;{sid})"),
        None => "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)".to_string(),
    }
}

pub struct GuardRpcHandler<B: WfpBackend> {
    backend: Arc<Mutex<B>>,
    shutdown: CancellationToken,
}

impl<B: WfpBackend> GuardRpcHandler<B> {
    pub fn new(backend: Arc<Mutex<B>>, shutdown: CancellationToken) -> Self {
        Self { backend, shutdown }
    }
}

#[async_trait]
impl<B: WfpBackend + 'static> RpcHandler for GuardRpcHandler<B> {
    async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "ping" => {
                let stats = self
                    .backend
                    .lock()
                    .map_err(|_| RpcError::internal("guard backend mutex poisoned"))?
                    .stats();
                Ok(json!({
                    "ok": true,
                    "service": FICTIL_GUARD_SERVICE_NAME,
                    "version": env!("CARGO_PKG_VERSION"),
                    "stats": stats,
                }))
            }
            "apply_policy" => {
                let rule: GuardPolicyRule = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(format!("invalid GuardPolicyRule: {e}")))?;
                let app_id = rule.app_id.clone();
                let mut guard = self
                    .backend
                    .lock()
                    .map_err(|_| RpcError::internal("guard backend mutex poisoned"))?;
                let filter_count = guard
                    .apply_policy(rule)
                    .map_err(|e| RpcError::internal(e))?;
                let stats = guard.stats();
                Ok(json!({
                    "ok": true,
                    "appId": app_id,
                    "filterCount": filter_count,
                    "stats": stats,
                }))
            }
            "remove_policy" => {
                let app_id = params
                    .get("appId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| RpcError::invalid_params("missing appId"))?
                    .to_string();
                let mut guard = self
                    .backend
                    .lock()
                    .map_err(|_| RpcError::internal("guard backend mutex poisoned"))?;
                let removed = guard
                    .remove_policy(&app_id)
                    .map_err(|e| RpcError::internal(e))?;
                let stats = guard.stats();
                Ok(json!({
                    "ok": true,
                    "appId": app_id,
                    "removedFilters": removed,
                    "stats": stats,
                }))
            }
            "clear_all" => {
                let mut guard = self
                    .backend
                    .lock()
                    .map_err(|_| RpcError::internal("guard backend mutex poisoned"))?;
                let removed = guard
                    .clear_all()
                    .map_err(|e| RpcError::internal(e))?;
                let stats = guard.stats();
                Ok(json!({
                    "ok": true,
                    "removedFilters": removed,
                    "stats": stats,
                }))
            }
            "shutdown" => {
                let token = self.shutdown.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    token.cancel();
                });
                Ok(json!({ "ok": true }))
            }
            other => Err(RpcError::method_not_found(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wfp::InMemoryWfpEngine;
    use fictil_core::NetworkPolicy;
    use fictil_ipc::{IpcClient, IpcServer};
    use std::time::Duration;

    #[test]
    fn guard_sddl_never_grants_everyone_or_appcontainer() {
        let default_sddl = build_guard_pipe_sddl(None);
        assert!(default_sddl.contains("SY"));
        assert!(default_sddl.contains("BA"));
        assert!(default_sddl.contains("IU"));
        assert!(!default_sddl.contains("WD"));
        assert!(!default_sddl.contains("AC"));

        let user_sddl = build_guard_pipe_sddl(Some("S-1-5-21-100-200-300-1001"));
        assert!(user_sddl.contains("S-1-5-21-100-200-300-1001"));
        assert!(!user_sddl.contains("WD"));
        assert!(!user_sddl.contains("AC"));
    }

    #[tokio::test]
    async fn guard_ipc_roundtrip_applies_and_removes_policy() {
        let pipe = format!(r"\\.\pipe\fictil-guard-test-{}", std::process::id());
        let shutdown = CancellationToken::new();
        let backend = Arc::new(Mutex::new(InMemoryWfpEngine::new()));
        let handler = Arc::new(GuardRpcHandler::new(Arc::clone(&backend), shutdown.clone()));
        let server = IpcServer::bind(&pipe).unwrap();
        let server_shutdown = shutdown.clone();
        let server_task = tokio::spawn(async move { server.serve(handler, server_shutdown).await });

        let mut client = IpcClient::connect_with_retry(&pipe, Duration::from_secs(2))
            .await
            .unwrap();

        let ping = client.call("ping", json!({})).await.unwrap();
        assert_eq!(ping["ok"], true);
        assert_eq!(ping["stats"]["mode"], "mock");

        let applied = client
            .call(
                "apply_policy",
                serde_json::to_value(GuardPolicyRule {
                    app_id: "notes".into(),
                    appcontainer_sid: Some("S-1-15-2-1-2-3".into()),
                    app_exe_path: None,
                    network_policy: NetworkPolicy::Allowlist,
                    gateway_port: Some(18080),
                    allowed_loopback_ports: vec![3000],
                })
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(applied["filterCount"], 8);
        assert_eq!(applied["stats"]["activeApps"], 1);

        let removed = client
            .call("remove_policy", json!({ "appId": "notes" }))
            .await
            .unwrap();
        assert_eq!(removed["removedFilters"], 8);
        assert_eq!(removed["stats"]["activeApps"], 0);

        let _ = client.call("shutdown", json!({})).await.unwrap();
        server_task.await.unwrap().unwrap();
    }
}
