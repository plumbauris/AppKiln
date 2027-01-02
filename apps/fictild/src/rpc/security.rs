use crate::daemon::{current_utc_rfc3339, DaemonHandler};
use crate::rpc::{
    optional_usize, read_manifest_if_present, required_non_empty_str, validate_and_normalize_app_id,
};
use fictil_agent::{audit_workspace, SecurityAuditReport};
use fictil_core::{
    validate_domain_pattern, AppKind, AppLocalState, AppPermissionsRecord, CapabilitySet,
    DeclaredPermissions, FictilRoot, FolderAccessMode, GrantedFolder, IsolationLevel,
    NetworkAuditDecision, NetworkAuditEvent, NetworkPolicy, RegistryDb,
};
use fictil_gateway::AppEgressPolicy;
use fictil_ipc::RpcError;
use fictil_sandbox::{
    derive_appcontainer_sid_string, validate_grantable_host_folder, FictilGuardClient,
    GuardPolicySpec,
};
use fictil_window::RunnerNetworkPolicy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use uuid::Uuid;

const MAX_PENDING_NETWORK_ALERTS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingNetworkAlert {
    pub id: String,
    pub app_id: String,
    pub app_name: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub reason: String,
    pub timestamp: String,
    pub count: u32,
}

#[derive(Clone, Debug, Default)]
struct SessionNetworkOverrides {
    session_allowed_domains: Vec<String>,
    blocked_domains: Vec<String>,
}

#[derive(Default)]
struct SecurityCoordinatorInner {
    pending_alerts: VecDeque<PendingNetworkAlert>,
    overrides: HashMap<String, SessionNetworkOverrides>,
}

#[derive(Clone)]
pub(crate) struct SecurityCoordinator {
    inner: Arc<StdMutex<SecurityCoordinatorInner>>,
    guard_client: FictilGuardClient,
}

impl Default for SecurityCoordinator {
    fn default() -> Self {
        Self::new(FictilGuardClient::default())
    }
}

impl SecurityCoordinator {
    pub(crate) fn new(guard_client: FictilGuardClient) -> Self {
        Self {
            inner: Arc::new(StdMutex::new(SecurityCoordinatorInner::default())),
            guard_client,
        }
    }

    pub(crate) fn guard_client(&self) -> &FictilGuardClient {
        &self.guard_client
    }

    pub(crate) fn get_overrides(&self, app_id: &str) -> (Vec<String>, Vec<String>) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .overrides
            .get(app_id)
            .map(|o| {
                (
                    o.session_allowed_domains.clone(),
                    o.blocked_domains.clone(),
                )
            })
            .unwrap_or_default()
    }

    pub(crate) fn add_session_allow(&self, app_id: &str, host: &str) {
        let normalized = normalize_domain_entry(host);
        if normalized.is_empty() {
            return;
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.overrides.entry(app_id.to_string()).or_default();
        entry.blocked_domains.retain(|d| d != &normalized);
        if !entry.session_allowed_domains.iter().any(|d| d == &normalized) {
            entry.session_allowed_domains.push(normalized.clone());
        }
        guard
            .pending_alerts
            .retain(|a| !(a.app_id == app_id && a.host.eq_ignore_ascii_case(&normalized)));
    }

    pub(crate) fn add_blocked_domain(&self, app_id: &str, host: &str) {
        let normalized = normalize_domain_entry(host);
        if normalized.is_empty() {
            return;
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.overrides.entry(app_id.to_string()).or_default();
        entry.session_allowed_domains.retain(|d| d != &normalized);
        if !entry.blocked_domains.iter().any(|d| d == &normalized) {
            entry.blocked_domains.push(normalized.clone());
        }
        guard
            .pending_alerts
            .retain(|a| !(a.app_id == app_id && a.host.eq_ignore_ascii_case(&normalized)));
    }

    pub(crate) fn set_blocked_domains(&self, app_id: &str, domains: Vec<String>) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.overrides.entry(app_id.to_string()).or_default();
        entry.blocked_domains = domains;
    }

    pub(crate) fn remove_blocked_domain(&self, app_id: &str, host: &str) {
        let normalized = normalize_domain_entry(host);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = guard.overrides.get_mut(app_id) {
            entry.blocked_domains.retain(|d| d != &normalized);
        }
        guard
            .pending_alerts
            .retain(|a| !(a.app_id == app_id && a.host.eq_ignore_ascii_case(&normalized)));
    }

    pub(crate) fn enqueue_blocked_alert(
        &self,
        app_id: &str,
        app_name: String,
        host: &str,
        port: Option<u16>,
        reason: String,
        timestamp: String,
    ) {
        let normalized = normalize_domain_entry(host);
        if normalized.is_empty() {
            return;
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(ov) = guard.overrides.get(app_id) {
            // Suppress toast spam for hosts the user already explicitly blocked or allowed.
            if ov.blocked_domains.iter().any(|d| d == &normalized)
                || ov.session_allowed_domains.iter().any(|d| d == &normalized)
            {
                return;
            }
        }
        if let Some(existing) = guard
            .pending_alerts
            .iter_mut()
            .find(|a| a.app_id == app_id && a.host.eq_ignore_ascii_case(&normalized))
        {
            existing.count = existing.count.saturating_add(1);
            existing.timestamp = timestamp;
            existing.port = port.or(existing.port);
            existing.reason = reason;
            return;
        }
        while guard.pending_alerts.len() >= MAX_PENDING_NETWORK_ALERTS {
            guard.pending_alerts.pop_front();
        }
        guard.pending_alerts.push_back(PendingNetworkAlert {
            id: Uuid::new_v4().to_string(),
            app_id: app_id.to_string(),
            app_name,
            host: normalized,
            port,
            reason,
            timestamp,
            count: 1,
        });
    }

    pub(crate) fn list_alerts(&self, app_id: Option<&str>) -> Vec<PendingNetworkAlert> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .pending_alerts
            .iter()
            .filter(|a| app_id.is_none_or(|id| a.app_id == id))
            .cloned()
            .collect()
    }

    pub(crate) fn dismiss_alert(&self, alert_id: Option<&str>, app_id: &str, host: &str) {
        let normalized = normalize_domain_entry(host);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.pending_alerts.retain(|a| {
            if let Some(id) = alert_id {
                if a.id == id {
                    return false;
                }
            }
            !(a.app_id == app_id && a.host.eq_ignore_ascii_case(&normalized))
        });
    }

    pub(crate) fn clear_app(&self, app_id: &str) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.overrides.remove(app_id);
        guard.pending_alerts.retain(|a| a.app_id != app_id);
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPermissionsView {
    pub app_id: String,
    pub isolation_level: IsolationLevel,
    pub effective_isolation: IsolationLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
    pub network_policy: NetworkPolicy,
    pub allowed_domains: Vec<String>,
    pub session_allowed_domains: Vec<String>,
    pub blocked_domains: Vec<String>,
    pub granted_folders: Vec<GrantedFolder>,
    pub capabilities: CapabilitySet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appcontainer_sid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_audit: Option<SecurityAuditReport>,
    pub guard_running: bool,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateAppPermissionsParams {
    app_id: String,
    #[serde(default)]
    isolation_level: Option<IsolationLevel>,
    #[serde(default)]
    network_policy: Option<NetworkPolicy>,
    #[serde(default)]
    allowed_domains: Option<Vec<String>>,
    #[serde(default)]
    blocked_domains: Option<Vec<String>>,
    #[serde(default)]
    capabilities: Option<CapabilitySet>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrantFolderParams {
    app_id: String,
    path: String,
    #[serde(default)]
    mode: FolderAccessMode,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolveNetworkAlertParams {
    #[serde(default)]
    alert_id: Option<String>,
    app_id: String,
    host: String,
    action: String,
}

fn normalize_domain_entry(raw: &str) -> String {
    raw.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn normalize_and_validate_domains(raw: &[String]) -> Result<Vec<String>, RpcError> {
    let mut out = Vec::new();
    for item in raw {
        let trimmed = normalize_domain_entry(item);
        if trimmed.is_empty() {
            continue;
        }
        validate_domain_pattern(&trimmed).map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !out.iter().any(|existing| existing == &trimmed) {
            out.push(trimmed);
        }
    }
    Ok(out)
}

impl DaemonHandler {
    /// Persists a `NetworkAuditEvent` into `registry.db` (if configured) and enqueues
    /// a deduplicated live alert whenever a request was blocked.
    pub(crate) async fn record_network_audit_and_alert(&self, event: NetworkAuditEvent) {
        let (registry_opt, app_name) = {
            let state = self.state.lock().await;
            let Some(ctx) = state.context.as_ref() else {
                return;
            };
            let reg = Arc::clone(&ctx.registry);
            let name = reg
                .lock()
                .ok()
                .and_then(|g| g.get_app(&event.app_id).ok().flatten())
                .map(|r| r.name)
                .unwrap_or_else(|| event.app_id.clone());
            (Some(reg), name)
        };

        if let Some(reg) = registry_opt {
            if let Ok(guard) = reg.lock() {
                let _ = guard.record_network_audit_event(&event);
            }
        }

        if event.decision == NetworkAuditDecision::Blocked {
            self.security.enqueue_blocked_alert(
                &event.app_id,
                app_name,
                &event.host,
                event.port,
                event
                    .reason
                    .unwrap_or_else(|| "blocked_by_policy".to_string()),
                event.timestamp,
            );
        }
    }

    pub(crate) fn load_or_synthesize_permissions_record(
        &self,
        root: &FictilRoot,
        registry: &Arc<StdMutex<RegistryDb>>,
        app_id: &str,
    ) -> Result<AppPermissionsRecord, RpcError> {
        let stored = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app_permissions(app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app permissions: {e}")))?
        };
        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        let local_state = root
            .try_app_local_state_path(app_id)
            .ok()
            .and_then(|p| AppLocalState::load_or_default(&p).ok())
            .unwrap_or_default();

        if let Some(mut rec) = stored {
            if rec.appcontainer_sid.is_none() {
                rec.appcontainer_sid = local_state
                    .appcontainer_sid
                    .or_else(|| derive_appcontainer_sid_string(app_id).ok());
            }
            if rec.granted_folders.is_empty() && !local_state.granted_folders.is_empty() {
                rec.granted_folders = local_state.granted_folders;
            }
            return Ok(rec);
        }

        let manifest = read_manifest_if_present(&sandbox_dir);
        let declared = local_state
            .permissions_override
            .or_else(|| manifest.and_then(|m| m.declared_permissions));
        let (isolation_level, network_policy, allowed_domains, capabilities) = match declared {
            Some(p) => (
                p.isolation_level,
                p.network_policy,
                p.allowed_domains,
                p.capabilities,
            ),
            None => (
                IsolationLevel::AppContainer,
                NetworkPolicy::Offline,
                Vec::new(),
                CapabilitySet::default(),
            ),
        };
        let sid = local_state
            .appcontainer_sid
            .or_else(|| derive_appcontainer_sid_string(app_id).ok());

        Ok(AppPermissionsRecord {
            app_id: app_id.to_string(),
            isolation_level,
            network_policy,
            allowed_domains,
            granted_folders: local_state.granted_folders,
            capabilities,
            appcontainer_sid: sid,
            security_audit_json: None,
            updated_at: current_utc_rfc3339(),
        })
    }

    pub(crate) fn build_runner_network_policy_for_app(
        &self,
        root: &FictilRoot,
        registry: &Arc<StdMutex<RegistryDb>>,
        app_id: &str,
    ) -> RunnerNetworkPolicy {
        let rec = self
            .load_or_synthesize_permissions_record(root, registry, app_id)
            .ok();
        let (session_allowed_domains, blocked_domains) = self.security.get_overrides(app_id);
        match rec {
            Some(r) => RunnerNetworkPolicy {
                policy: r.network_policy,
                allowed_domains: r.allowed_domains,
                session_allowed_domains,
                blocked_domains,
            },
            None => RunnerNetworkPolicy::default(),
        }
    }

    async fn build_permissions_view(
        &self,
        root: &FictilRoot,
        record: &AppPermissionsRecord,
    ) -> AppPermissionsView {
        let guard_status = self.security.guard_client().query_status().await;
        let guard_running = guard_status.pipe_reachable;
        let sandbox_dir = root.try_sandbox_dir(&record.app_id).ok();
        let manifest = sandbox_dir.as_deref().and_then(read_manifest_if_present);
        let needs_loopback = manifest
            .as_ref()
            .is_some_and(|m| matches!(m.kind, AppKind::Web | AppKind::Service));
        let (effective_isolation, degraded_reason) =
            if record.isolation_level == IsolationLevel::AppContainer
                && needs_loopback
                && !guard_running
            {
                (
                    IsolationLevel::UserlandCompat,
                    Some("fictil_guard_not_installed".to_string()),
                )
            } else {
                (record.isolation_level, None)
            };

        let (session_allowed_domains, blocked_domains) =
            self.security.get_overrides(&record.app_id);
        let security_audit = record
            .security_audit_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<SecurityAuditReport>(raw).ok());

        AppPermissionsView {
            app_id: record.app_id.clone(),
            isolation_level: record.isolation_level,
            effective_isolation,
            degraded_reason,
            network_policy: record.network_policy,
            allowed_domains: record.allowed_domains.clone(),
            session_allowed_domains,
            blocked_domains,
            granted_folders: record.granted_folders.clone(),
            capabilities: record.capabilities.clone(),
            appcontainer_sid: record.appcontainer_sid.clone(),
            security_audit,
            guard_running,
            updated_at: record.updated_at.clone(),
        }
    }

    fn persist_permissions_record(
        &self,
        root: &FictilRoot,
        registry: &Arc<StdMutex<RegistryDb>>,
        record: &AppPermissionsRecord,
    ) -> Result<(), RpcError> {
        {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.upsert_app_permissions(record).map_err(|e| {
                RpcError::internal(format!("failed to persist app permissions: {e}"))
            })?;
        }
        if let Ok(local_path) = root.try_app_local_state_path(&record.app_id) {
            let mut local = AppLocalState::load_or_default(&local_path).unwrap_or_default();
            local.appcontainer_sid = record.appcontainer_sid.clone();
            local.granted_folders = record.granted_folders.clone();
            local.permissions_override = Some(DeclaredPermissions {
                isolation_level: record.isolation_level,
                network_policy: record.network_policy,
                allowed_domains: record.allowed_domains.clone(),
                capabilities: record.capabilities.clone(),
                file_associations: Vec::new(),
                oauth_schemes: Vec::new(),
            });
            let _ = local.save(&local_path);
        }
        Ok(())
    }

    /// Hot-pushes the app's active network policy to Gateway, WebView2 runner, shared
    /// WidgetHost, and (when reachable) `FictilGuard` without restarting the running app.
    pub(crate) async fn hot_push_network_policy(&self, record: &AppPermissionsRecord) {
        let (session_allowed_domains, blocked_domains) =
            self.security.get_overrides(&record.app_id);
        let egress_policy = AppEgressPolicy {
            policy: record.network_policy,
            allowed_domains: record.allowed_domains.clone(),
            session_allowed_domains: session_allowed_domains.clone(),
            blocked_domains: blocked_domains.clone(),
        };
        let _ = self
            .gateway
            .issue_or_update_egress_policy(&record.app_id, egress_policy);

        let runner_policy = RunnerNetworkPolicy {
            policy: record.network_policy,
            allowed_domains: record.allowed_domains.clone(),
            session_allowed_domains,
            blocked_domains,
        };
        self.window_hub
            .update_network_policy(&record.app_id, &runner_policy)
            .await;
        let _ = self
            .widget_host
            .update_network_policy(&record.app_id, &runner_policy)
            .await;

        if let Some(sid) = record.appcontainer_sid.as_deref() {
            let status = self.security.guard_client().query_status().await;
            if status.pipe_reachable {
                let _ = self
                    .security
                    .guard_client()
                    .apply_policy(&GuardPolicySpec {
                        app_id: record.app_id.clone(),
                        appcontainer_sid: Some(sid.to_string()),
                        app_exe_path: None,
                        network_policy: record.network_policy,
                        gateway_port: Some(self.gateway.port()),
                        allowed_loopback_ports: Vec::new(),
                    })
                    .await;
            }
        }
    }

    pub(super) async fn handle_get_app_permissions(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(
            params
                .get("app_id")
                .or_else(|| params.get("appId"))
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("missing required field 'app_id'"))?,
        )?;
        let (root, _, _, registry) = self.snapshot_context().await?;
        let record = self.load_or_synthesize_permissions_record(&root, &registry, &app_id)?;
        let view = self.build_permissions_view(&root, &record).await;
        serde_json::to_value(view)
            .map_err(|e| RpcError::internal(format!("failed to serialize permissions: {e}")))
    }

    pub(super) async fn handle_update_app_permissions(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        // Support both snake_case and camelCase `app_id` / `appId`.
        let mut normalized_params = params;
        if let Some(obj) = normalized_params.as_object_mut() {
            if !obj.contains_key("appId") {
                if let Some(v) = obj.get("app_id").cloned() {
                    obj.insert("appId".into(), v);
                }
            }
            if !obj.contains_key("isolationLevel") {
                if let Some(v) = obj.get("isolation_level").cloned() {
                    obj.insert("isolationLevel".into(), v);
                }
            }
            if !obj.contains_key("networkPolicy") {
                if let Some(v) = obj.get("network_policy").cloned() {
                    obj.insert("networkPolicy".into(), v);
                }
            }
            if !obj.contains_key("allowedDomains") {
                if let Some(v) = obj.get("allowed_domains").cloned() {
                    obj.insert("allowedDomains".into(), v);
                }
            }
            if !obj.contains_key("blockedDomains") {
                if let Some(v) = obj.get("blocked_domains").cloned() {
                    obj.insert("blockedDomains".into(), v);
                }
            }
        }
        let parsed: UpdateAppPermissionsParams = serde_json::from_value(normalized_params)
            .map_err(|e| RpcError::invalid_params(format!("invalid permissions payload: {e}")))?;
        let app_id = validate_and_normalize_app_id(&parsed.app_id)?;
        let (root, settings, _, registry, _host_guard) = self.begin_host_op().await?;

        let mut record = self.load_or_synthesize_permissions_record(&root, &registry, &app_id)?;
        if let Some(level) = parsed.isolation_level {
            if matches!(level, IsolationLevel::HostUser | IsolationLevel::HostAdmin)
                && !settings.advanced_developer_mode
            {
                return Err(RpcError::invalid_request(
                    "host_user and host_admin modes require enabling Advanced Developer Mode in Settings",
                ));
            }
            record.isolation_level = level;
        }
        if let Some(policy) = parsed.network_policy {
            record.network_policy = policy;
        }
        if let Some(domains) = parsed.allowed_domains {
            record.allowed_domains = normalize_and_validate_domains(&domains)?;
        }
        if let Some(blocked) = parsed.blocked_domains {
            let valid_blocked = normalize_and_validate_domains(&blocked)?;
            self.security.set_blocked_domains(&app_id, valid_blocked);
        }
        if let Some(caps) = parsed.capabilities {
            record.capabilities = caps;
        }
        record.updated_at = current_utc_rfc3339();
        self.persist_permissions_record(&root, &registry, &record)?;
        self.hot_push_network_policy(&record).await;

        let view = self.build_permissions_view(&root, &record).await;
        serde_json::to_value(view)
            .map_err(|e| RpcError::internal(format!("failed to serialize permissions: {e}")))
    }

    pub(super) async fn handle_grant_app_folder(&self, params: Value) -> Result<Value, RpcError> {
        let mut normalized = params;
        if let Some(obj) = normalized.as_object_mut() {
            if !obj.contains_key("appId") {
                if let Some(v) = obj.get("app_id").cloned() {
                    obj.insert("appId".into(), v);
                }
            }
        }
        let parsed: GrantFolderParams = serde_json::from_value(normalized)
            .map_err(|e| RpcError::invalid_params(format!("invalid grant_app_folder params: {e}")))?;
        let app_id = validate_and_normalize_app_id(&parsed.app_id)?;
        let (root, _, _, registry, _host_guard) = self.begin_host_op().await?;

        let canonical = validate_grantable_host_folder(&root, parsed.path.trim())
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        let grant = GrantedFolder {
            path: canonical.to_string_lossy().into_owned(),
            mode: parsed.mode,
        };

        let mut record = self.load_or_synthesize_permissions_record(&root, &registry, &app_id)?;
        if let Some(existing) = record
            .granted_folders
            .iter_mut()
            .find(|g| g.path.eq_ignore_ascii_case(&grant.path))
        {
            existing.mode = grant.mode;
        } else {
            record.granted_folders.push(grant);
        }
        if let Some(ac) = self.supervisor.appcontainer_driver() {
            ac.apply_folder_grants(&app_id, &record.granted_folders)
                .await
                .map_err(|e| RpcError::internal(format!("failed to apply folder ACL: {e}")))?;
        }
        if record.appcontainer_sid.is_none() {
            record.appcontainer_sid = derive_appcontainer_sid_string(&app_id).ok();
        }
        record.updated_at = current_utc_rfc3339();
        self.persist_permissions_record(&root, &registry, &record)?;

        let view = self.build_permissions_view(&root, &record).await;
        serde_json::to_value(view)
            .map_err(|e| RpcError::internal(format!("failed to serialize permissions: {e}")))
    }

    pub(super) async fn handle_revoke_app_folder(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(
            params
                .get("app_id")
                .or_else(|| params.get("appId"))
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("missing required field 'app_id'"))?,
        )?;
        let raw_path = required_non_empty_str(&params, "path")?;
        let (root, _, _, registry, _host_guard) = self.begin_host_op().await?;

        let target_path = PathBuf::from(raw_path.trim());
        let normalized_path = std::fs::canonicalize(&target_path)
            .unwrap_or(target_path)
            .to_string_lossy()
            .into_owned();

        let mut record = self.load_or_synthesize_permissions_record(&root, &registry, &app_id)?;
        record.granted_folders.retain(|g| {
            !g.path.eq_ignore_ascii_case(raw_path.trim())
                && !g.path.eq_ignore_ascii_case(&normalized_path)
        });
        if let Some(ac) = self.supervisor.appcontainer_driver() {
            // Apply updated grants (revoking removed folder ACLs) before saving local state.
            let _ = ac
                .apply_folder_grants(&app_id, &record.granted_folders)
                .await;
        }
        record.updated_at = current_utc_rfc3339();
        self.persist_permissions_record(&root, &registry, &record)?;

        let view = self.build_permissions_view(&root, &record).await;
        serde_json::to_value(view)
            .map_err(|e| RpcError::internal(format!("failed to serialize permissions: {e}")))
    }

    pub(super) async fn handle_list_network_audit_events(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(
            params
                .get("app_id")
                .or_else(|| params.get("appId"))
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("missing required field 'app_id'"))?,
        )?;
        let limit = optional_usize(&params, "limit")?.unwrap_or(50).min(200);
        let (_, _, _, registry) = self.snapshot_context().await?;
        let events = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .list_network_audit_events(&app_id, limit)
                .map_err(|e| RpcError::internal(format!("failed to list audit events: {e}")))?
        };
        Ok(json!({ "events": events }))
    }

    pub(super) async fn handle_poll_network_alerts(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = match params
            .get("app_id")
            .or_else(|| params.get("appId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(validate_and_normalize_app_id(raw)?),
            None => None,
        };
        let alerts = self.security.list_alerts(app_id.as_deref());
        Ok(json!({ "alerts": alerts }))
    }

    pub(super) async fn handle_resolve_network_alert(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let mut normalized = params;
        if let Some(obj) = normalized.as_object_mut() {
            if !obj.contains_key("appId") {
                if let Some(v) = obj.get("app_id").cloned() {
                    obj.insert("appId".into(), v);
                }
            }
            if !obj.contains_key("alertId") {
                if let Some(v) = obj.get("alert_id").cloned() {
                    obj.insert("alertId".into(), v);
                }
            }
        }
        let parsed: ResolveNetworkAlertParams = serde_json::from_value(normalized).map_err(|e| {
            RpcError::invalid_params(format!("invalid resolve_network_alert params: {e}"))
        })?;
        let app_id = validate_and_normalize_app_id(&parsed.app_id)?;
        let host = normalize_domain_entry(&parsed.host);
        if host.is_empty() {
            return Err(RpcError::invalid_params("host must not be empty"));
        }

        let (root, _, _, registry, _host_guard) = self.begin_host_op().await?;
        let mut record = self.load_or_synthesize_permissions_record(&root, &registry, &app_id)?;

        match parsed.action.trim() {
            "allow_once" => {
                validate_domain_pattern(&host)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.security.add_session_allow(&app_id, &host);
                self.hot_push_network_policy(&record).await;
            }
            "allow_always" => {
                validate_domain_pattern(&host)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.security.remove_blocked_domain(&app_id, &host);
                if !record.allowed_domains.iter().any(|d| d == &host) {
                    record.allowed_domains.push(host.clone());
                }
                if record.network_policy == NetworkPolicy::Offline {
                    record.network_policy = NetworkPolicy::Allowlist;
                }
                record.updated_at = current_utc_rfc3339();
                self.persist_permissions_record(&root, &registry, &record)?;
                self.hot_push_network_policy(&record).await;
            }
            "block_always" => {
                validate_domain_pattern(&host)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                record.allowed_domains.retain(|d| d != &host);
                self.security.add_blocked_domain(&app_id, &host);
                record.updated_at = current_utc_rfc3339();
                self.persist_permissions_record(&root, &registry, &record)?;
                self.hot_push_network_policy(&record).await;
            }
            "dismiss" => {
                self.security
                    .dismiss_alert(parsed.alert_id.as_deref(), &app_id, &host);
            }
            other => {
                return Err(RpcError::invalid_params(format!(
                    "unsupported network alert action '{other}'; expected allow_once, allow_always, block_always, or dismiss"
                )));
            }
        }

        let view = self.build_permissions_view(&root, &record).await;
        Ok(json!({
            "ok": true,
            "permissions": view,
        }))
    }

    pub(super) async fn handle_run_security_audit(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(
            params
                .get("app_id")
                .or_else(|| params.get("appId"))
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("missing required field 'app_id'"))?,
        )?;
        let (root, _, _, registry, _host_guard) = self.begin_host_op().await?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        let workspace_dir = sandbox_dir.join("workspace");
        let target_dir = if workspace_dir.is_dir() {
            workspace_dir
        } else if sandbox_dir.is_dir() {
            sandbox_dir
        } else {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        };

        let report = tokio::task::spawn_blocking(move || audit_workspace(&target_dir))
            .await
            .map_err(|e| RpcError::internal(format!("security audit task failed: {e}")))?
            .map_err(|e| RpcError::internal(format!("security audit failed: {e}")))?;

        let mut record = self.load_or_synthesize_permissions_record(&root, &registry, &app_id)?;
        record.security_audit_json = serde_json::to_string(&report).ok();
        record.updated_at = current_utc_rfc3339();
        self.persist_permissions_record(&root, &registry, &record)?;

        Ok(json!({ "report": report }))
    }

    pub(super) async fn handle_get_guard_status(&self) -> Result<Value, RpcError> {
        let status = self.security.guard_client().query_status().await;
        serde_json::to_value(status)
            .map_err(|e| RpcError::internal(format!("failed to serialize guard status: {e}")))
    }

    pub(super) async fn handle_install_fictil_guard(&self) -> Result<Value, RpcError> {
        let exe = FictilGuardClient::find_guard_binary().ok_or_else(|| {
            RpcError::invalid_request(
                "fictil-guard.exe was not found next to fictild.exe; reinstall Fictil to restore it",
            )
        })?;
        let status = self
            .security
            .guard_client()
            .install_via_uac(&exe)
            .await
            .map_err(|e| RpcError::internal(e.to_string()))?;
        serde_json::to_value(status)
            .map_err(|e| RpcError::internal(format!("failed to serialize guard status: {e}")))
    }

    pub(super) async fn handle_uninstall_fictil_guard(&self) -> Result<Value, RpcError> {
        let exe = FictilGuardClient::find_guard_binary().ok_or_else(|| {
            RpcError::invalid_request(
                "fictil-guard.exe was not found next to fictild.exe",
            )
        })?;
        let status = self
            .security
            .guard_client()
            .uninstall_via_uac(&exe)
            .await
            .map_err(|e| RpcError::internal(e.to_string()))?;
        serde_json::to_value(status)
            .map_err(|e| RpcError::internal(format!("failed to serialize guard status: {e}")))
    }
}
