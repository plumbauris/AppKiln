use crate::daemon::DaemonHandler;
use crate::rpc::optional_trimmed_str_alias;
use fictil_agent::{
    detect_all_local_clis, fetch_provider_models_with_cli_path, AgentError,
};
use fictil_core::{AiProviderKind, SecretStore};
use fictil_ipc::RpcError;
use serde_json::{json, Value};
use std::collections::HashMap;

impl DaemonHandler {
    pub(super) async fn handle_fetch_provider_models(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let protocol_val = params
            .get("protocol")
            .cloned()
            .ok_or_else(|| RpcError::invalid_params("missing required field 'protocol'"))?;
        let protocol: AiProviderKind = serde_json::from_value(protocol_val)
            .map_err(|e| RpcError::invalid_params(format!("invalid protocol: {e}")))?;
        let base_url = optional_trimmed_str_alias(&params, "base_url", "baseUrl")?;
        let cli_path = optional_trimmed_str_alias(&params, "cli_path", "cliPath")?;
        let secret_key_name =
            optional_trimmed_str_alias(&params, "secret_key_name", "secretKeyName")?;
        // Never log or persist api_key_override.
        let api_key_override =
            optional_trimmed_str_alias(&params, "api_key_override", "apiKeyOverride")?;

        // Snapshot context and release self.state lock BEFORE performing network or subprocess I/O.
        let (root, settings, _, _) = self.snapshot_context().await?;
        let api_key = if protocol.is_local_cli() {
            String::new()
        } else if let Some(override_key) = api_key_override {
            override_key
        } else {
            let key_name = secret_key_name
                .as_deref()
                .unwrap_or_else(|| protocol.secret_key_name());
            SecretStore::get_secret(&root.secrets_path(), key_name)
                .map_err(|e| RpcError::internal(format!("failed to read secret: {e}")))?
                .unwrap_or_default()
        };

        let models = fetch_provider_models_with_cli_path(
            protocol,
            base_url.as_deref(),
            cli_path.as_deref(),
            api_key,
            settings.inherit_system_proxy,
        )
        .await
        .map_err(|err| match err {
            AgentError::InvalidConfig(msg) => RpcError::invalid_params(msg),
            other => RpcError::internal(other.to_string()),
        })?;
        Ok(json!({ "models": models }))
    }

    pub(super) async fn handle_detect_local_clis(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let mut custom_paths: HashMap<AiProviderKind, String> = HashMap::new();
        let inherit_system_proxy = match self.snapshot_context().await {
            Ok((_, settings, _, _)) => {
                for profile in &settings.ai.providers {
                    if profile.protocol.is_local_cli() {
                        if let Some(ref p) = profile.cli_path {
                            let trimmed = p.trim();
                            if !trimmed.is_empty() {
                                custom_paths
                                    .entry(profile.protocol)
                                    .or_insert_with(|| trimmed.to_string());
                            }
                        }
                    }
                }
                settings.inherit_system_proxy
            }
            Err(_) => true,
        };

        if let Some(raw_map) = params
            .get("custom_paths")
            .or_else(|| params.get("customPaths"))
        {
            if let Some(obj) = raw_map.as_object() {
                for (k, v) in obj {
                    let protocol: AiProviderKind =
                        serde_json::from_value(Value::String(k.clone())).map_err(|e| {
                            RpcError::invalid_params(format!(
                                "invalid protocol key '{k}' in custom_paths: {e}"
                            ))
                        })?;
                    if !protocol.is_local_cli() {
                        continue;
                    }
                    match v {
                        Value::Null => {
                            custom_paths.remove(&protocol);
                        }
                        Value::String(s) => {
                            let trimmed = s.trim();
                            if trimmed.is_empty() {
                                custom_paths.remove(&protocol);
                            } else {
                                custom_paths.insert(protocol, trimmed.to_string());
                            }
                        }
                        _ => {
                            return Err(RpcError::invalid_params(format!(
                                "custom_paths['{k}'] must be a string or null"
                            )));
                        }
                    }
                }
            } else if !raw_map.is_null() {
                return Err(RpcError::invalid_params(
                    "field 'custom_paths' must be an object",
                ));
            }
        }

        let clis = detect_all_local_clis(&custom_paths, inherit_system_proxy).await;
        Ok(json!({ "clis": clis }))
    }
}
