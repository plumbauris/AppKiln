use crate::supervisor::byok::redact_byok_token_patterns;
use fictil_agent::{AgentError, ApprovalDecision, ApprovalPrompter, ApprovalRequest};
use fictil_core::{AppKind, AppLocalState, FictilManifest, FictilRoot, Settings};
use fictil_gateway::{
    AppEgressPolicy, ByokLease, ByokProxyConfig, ByokUpstreamConfig, EgressProxyLease,
    GatewayError, GatewayServer, NetworkAuditSink, UpstreamTarget,
};
use fictil_sandbox::{
    HostToolSandbox, SandboxDriver, SandboxDriverRegistry, SandboxHandleId, WinAppContainerSandbox,
    WinUserlandSandbox, DRIVER_ID_WIN_APPCONTAINER, DRIVER_ID_WIN_USERLAND,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub(super) const MAX_LOG_BUFFER_LINES: usize = 500;
pub(super) const EXIT_WATCH_POLL_INTERVAL: Duration = Duration::from_millis(250);
pub(super) const READINESS_EXIT_POLL_INTERVAL: Duration = Duration::from_millis(100);
pub(super) const RUNNER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

pub struct GatewayHolder {
    port: u16,
    pac_url: String,
    inner: StdMutex<Option<GatewayServer>>,
}

impl GatewayHolder {
    pub fn new(server: GatewayServer) -> Self {
        let port = server.port();
        let pac_url = server.pac_url();
        Self {
            port,
            pac_url,
            inner: StdMutex::new(Some(server)),
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn pac_url(&self) -> &str {
        &self.pac_url
    }

    pub fn app_pac_url(&self, app_id: &str) -> String {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_ref()
            .map(|g| g.app_pac_url(app_id))
            .unwrap_or_else(|| self.pac_url.clone())
    }

    pub fn set_network_audit_sink(&self, sink: Option<NetworkAuditSink>) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(gateway) = guard.as_ref() {
            gateway.set_network_audit_sink(sink);
        }
    }

    pub fn issue_or_update_egress_policy(
        &self,
        app_id: &str,
        policy: AppEgressPolicy,
    ) -> Result<EgressProxyLease, String> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(gateway) = guard.as_ref() else {
            return Err("gateway is shutting down".into());
        };
        Ok(gateway.issue_or_update_egress_policy(app_id, policy))
    }

    pub fn revoke_egress_policy(&self, app_id: &str) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(gateway) = guard.as_ref() {
            gateway.revoke_egress_policy(app_id);
        }
    }

    pub fn set_route(&self, app_id: &str, target: UpstreamTarget) -> Result<(), String> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(gateway) = guard.as_ref() else {
            return Err("gateway is shutting down".into());
        };
        gateway.set_route(app_id, target);
        Ok(())
    }

    pub fn remove_route(&self, app_id: &str) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(gateway) = guard.as_ref() {
            gateway.remove_route(app_id);
        }
    }

    pub fn issue_byok_token(
        &self,
        app_id: &str,
        upstream: ByokUpstreamConfig,
    ) -> Result<ByokLease, String> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(gateway) = guard.as_ref() else {
            return Err("gateway is shutting down".into());
        };
        gateway
            .issue_byok_token(app_id, upstream)
            .map_err(format_gateway_error)
    }

    pub fn revoke_byok_token(&self, app_id: &str) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(gateway) = guard.as_ref() {
            gateway.revoke_byok_token(app_id);
        }
    }

    pub fn has_byok_token(&self, app_id: &str) -> bool {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_ref()
            .is_some_and(|gateway| gateway.has_byok_token(app_id))
    }

    pub fn update_byok_upstream(
        &self,
        app_id: &str,
        upstream: ByokUpstreamConfig,
    ) -> Result<(), String> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(gateway) = guard.as_ref() else {
            return Err("gateway is shutting down".into());
        };
        gateway
            .update_byok_upstream(app_id, upstream)
            .map_err(format_gateway_error)
    }

    pub fn update_all_byok_upstreams(&self, upstream: ByokUpstreamConfig) -> Result<(), String> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(gateway) = guard.as_ref() else {
            return Err("gateway is shutting down".into());
        };
        gateway
            .update_all_byok_upstreams(upstream)
            .map_err(format_gateway_error)
    }

    pub fn set_inherit_system_proxy(&self, inherit_system_proxy: bool) {
        let proxy_cfg = resolve_byok_proxy_config(inherit_system_proxy);
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(gateway) = guard.as_ref() {
            let _ = gateway.set_byok_proxy_config(&proxy_cfg);
        }
    }

    pub fn take(&self) -> Option<GatewayServer> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

fn resolve_byok_proxy_config(inherit_system_proxy: bool) -> ByokProxyConfig {
    let has_explicit_env = [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .any(|k| {
        std::env::var(k)
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
    });
    if has_explicit_env {
        return ByokProxyConfig::KeepEnvDefault;
    }
    if !inherit_system_proxy {
        return ByokProxyConfig::DirectNoProxy;
    }
    let Some(cfg) = fictil_sandbox::detect_system_proxy() else {
        return ByokProxyConfig::DirectNoProxy;
    };
    if cfg.http_proxy.is_none() && cfg.https_proxy.is_none() {
        return ByokProxyConfig::DirectNoProxy;
    }
    let mut extras = Vec::new();
    if let Ok(existing) = std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")) {
        if !existing.trim().is_empty() {
            extras.push(existing);
        }
    }
    if let Some(bypass) = cfg.bypass {
        extras.push(bypass);
    }
    let no_proxy = fictil_sandbox::merge_no_proxy(extras.iter().map(String::as_str));
    ByokProxyConfig::Explicit {
        http_proxy: cfg.http_proxy,
        https_proxy: cfg.https_proxy,
        no_proxy,
    }
}

fn format_gateway_error(err: GatewayError) -> String {
    err.to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServeMode {
    StaticDist,
    DevServer,
    NativeGui,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RebuildOutcome {
    SwitchedToStatic { dist_dir: String },
    RebuiltBinary { binary_path: String },
    FallbackToDev { error: String },
    NotApplicable,
}

#[derive(Clone, Debug, Serialize)]
pub struct LaunchOutcome {
    pub app_id: String,
    pub kind: AppKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner_pid: Option<u32>,
    pub root_pid: u32,
    pub serve_mode: ServeMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(default)]
    pub widget_focused: bool,
}

pub(super) struct ManagedAppEntry {
    pub(super) app_id: String,
    pub(super) kind: AppKind,
    pub(super) serve_mode: ServeMode,
    pub(super) driver: Option<Arc<dyn SandboxDriver>>,
    pub(super) handle_id: Option<SandboxHandleId>,
    pub(super) extra_handles: Vec<(String, SandboxHandleId)>,
    pub(super) graceful_close_timeout: Duration,
    pub(super) root_pid: u32,
    pub(super) origin: Option<String>,
    pub(super) runner_pid: Option<u32>,
    pub(super) runner_stop: Option<CancellationToken>,
    pub(super) runner_task: Option<JoinHandle<()>>,
    pub(super) overlay_pid: Option<u32>,
    pub(super) overlay_stop: Option<CancellationToken>,
    pub(super) overlay_task: Option<JoinHandle<()>>,
    pub(super) generation: u64,
    pub(super) backend_watch_stop: CancellationToken,
    pub(super) backend_watch_task: Option<JoinHandle<()>>,
}

pub(super) struct ExistingAppSnapshot {
    pub(super) kind: AppKind,
    pub(super) serve_mode: ServeMode,
    pub(super) driver: Option<Arc<dyn SandboxDriver>>,
    pub(super) handle_id: Option<SandboxHandleId>,
    pub(super) root_pid: u32,
    pub(super) origin: Option<String>,
    pub(super) runner_pid: Option<u32>,
    pub(super) overlay_pid: Option<u32>,
    pub(super) generation: u64,
}

pub(super) struct DenyAllPrompter;

#[async_trait::async_trait]
impl ApprovalPrompter for DenyAllPrompter {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError> {
        Err(AgentError::ApprovalDenied(req.raw_command))
    }
}

pub struct ManagedAppSupervisor {
    pub(super) drivers: StdRwLock<Arc<SandboxDriverRegistry>>,
    pub(super) gateway: Arc<GatewayHolder>,
    pub(super) daemon_pipe: String,
    pub(super) shutdown_token: CancellationToken,
    pub(super) shutting_down: AtomicBool,
    pub(super) next_generation: AtomicU64,
    pub(super) apps: StdMutex<HashMap<String, ManagedAppEntry>>,
    pub(super) deleting_apps: StdMutex<HashSet<String>>,
    pub(super) in_flight_cancels: StdMutex<HashMap<String, CancellationToken>>,
    pub(super) launch_locks: StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    pub(super) byok_tokens: StdMutex<HashMap<String, Vec<String>>>,
    pub(super) log_buffers: StdMutex<HashMap<String, VecDeque<String>>>,
}

impl ManagedAppSupervisor {
    pub fn new(
        initial_driver: Option<Arc<WinUserlandSandbox>>,
        gateway: Arc<GatewayHolder>,
        daemon_pipe: String,
        shutdown_token: CancellationToken,
    ) -> Self {
        let registry = match initial_driver {
            Some(driver) => {
                let reg = SandboxDriverRegistry::with_win_userland(Arc::clone(&driver));
                reg.register(Arc::new(WinAppContainerSandbox::new(
                    driver.root().clone(),
                    driver.current_settings(),
                )));
                reg.register(Arc::new(HostToolSandbox::new(
                    driver.root().clone(),
                    driver.current_settings(),
                )));
                reg
            }
            None => SandboxDriverRegistry::new(),
        };
        Self::with_registry(Arc::new(registry), gateway, daemon_pipe, shutdown_token)
    }

    pub fn with_registry(
        registry: Arc<SandboxDriverRegistry>,
        gateway: Arc<GatewayHolder>,
        daemon_pipe: String,
        shutdown_token: CancellationToken,
    ) -> Self {
        Self {
            drivers: StdRwLock::new(registry),
            gateway,
            daemon_pipe,
            shutdown_token,
            shutting_down: AtomicBool::new(false),
            next_generation: AtomicU64::new(1),
            apps: StdMutex::new(HashMap::new()),
            deleting_apps: StdMutex::new(HashSet::new()),
            in_flight_cancels: StdMutex::new(HashMap::new()),
            launch_locks: StdMutex::new(HashMap::new()),
            byok_tokens: StdMutex::new(HashMap::new()),
            log_buffers: StdMutex::new(HashMap::new()),
        }
    }

    #[allow(dead_code)]
    pub fn set_registry(&self, registry: Arc<SandboxDriverRegistry>) {
        if let Some(win_userland) = registry.win_userland() {
            let inherit_proxy = win_userland.current_settings().inherit_system_proxy;
            self.gateway.set_inherit_system_proxy(inherit_proxy);
        }
        *self
            .drivers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = registry;
    }

    pub fn registry(&self) -> Arc<SandboxDriverRegistry> {
        Arc::clone(
            &self
                .drivers
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    #[allow(dead_code)]
    pub fn register_driver(&self, driver: Arc<dyn SandboxDriver>) {
        self.registry().register(driver);
    }

    pub fn set_driver(&self, driver: Arc<WinUserlandSandbox>) {
        let inherit_proxy = driver.current_settings().inherit_system_proxy;
        self.gateway.set_inherit_system_proxy(inherit_proxy);
        let registry = SandboxDriverRegistry::with_win_userland(Arc::clone(&driver));
        registry.register(Arc::new(WinAppContainerSandbox::new(
            driver.root().clone(),
            driver.current_settings(),
        )));
        registry.register(Arc::new(HostToolSandbox::new(
            driver.root().clone(),
            driver.current_settings(),
        )));
        *self
            .drivers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(registry);
    }

    pub fn driver(&self) -> Option<Arc<WinUserlandSandbox>> {
        self.registry().win_userland()
    }

    pub fn appcontainer_driver(&self) -> Option<Arc<dyn SandboxDriver>> {
        self.registry().get(DRIVER_ID_WIN_APPCONTAINER)
    }

    pub async fn destroy_app_sandbox(&self, app_id: &str) {
        if let Some(ac) = self.appcontainer_driver() {
            let _ = ac.destroy_sandbox(app_id).await;
        }
    }

    pub(super) fn resolve_driver_for_app(
        &self,
        root: &FictilRoot,
        app_id: &str,
        manifest: &FictilManifest,
    ) -> Option<Arc<dyn SandboxDriver>> {
        self.resolve_driver_for_app_with_guard(root, app_id, manifest, false)
            .map(|(drv, _)| drv)
    }

    /// Dual-mode driver resolution:
    /// - Offline native/CLI apps enter real `WinAppContainerSandbox` with zero admin rights.
    /// - Loopback Web/Service backends enter `WinAppContainerSandbox` when `FictilGuard` is
    ///   running, and gracefully degrade to `WinUserlandSandbox` (with a clear reason) otherwise.
    pub(super) fn resolve_driver_for_app_with_guard(
        &self,
        root: &FictilRoot,
        app_id: &str,
        manifest: &FictilManifest,
        guard_running: bool,
    ) -> Option<(Arc<dyn SandboxDriver>, Option<&'static str>)> {
        let local_state = root
            .try_app_local_state_path(app_id)
            .ok()
            .and_then(|path| AppLocalState::load_or_default(&path).ok())
            .unwrap_or_default();
        let explicit_driver_id = local_state.driver_id.as_deref();
        let desired_isolation = local_state
            .permissions_override
            .as_ref()
            .or(manifest.declared_permissions.as_ref())
            .map(|p| p.isolation_level)
            .unwrap_or(fictil_core::IsolationLevel::UserlandCompat);

        let needs_loopback = matches!(manifest.kind, AppKind::Web | AppKind::Service);
        let uses_real_windows_drivers = self.registry().win_userland().is_some();
        if explicit_driver_id.is_none()
            && uses_real_windows_drivers
            && desired_isolation == fictil_core::IsolationLevel::AppContainer
            && needs_loopback
            && !guard_running
        {
            let fallback = self
                .registry()
                .get(DRIVER_ID_WIN_USERLAND)
                .or_else(|| self.registry().default_driver())?;
            return Some((fallback, Some("fictil_guard_not_installed")));
        }

        let driver = self
            .registry()
            .resolve_for_app(explicit_driver_id, desired_isolation)?;
        Some((driver, None))
    }

    pub(super) fn default_driver(&self) -> Option<Arc<dyn SandboxDriver>> {
        self.registry().default_driver()
    }

    pub fn update_settings(&self, next: Settings) {
        self.gateway
            .set_inherit_system_proxy(next.inherit_system_proxy);
        self.registry().update_settings(next);
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    pub fn begin_shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.shutdown_token.cancel();
    }

    pub fn has_running_apps(&self) -> bool {
        !self
            .apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }

    pub fn running_app_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .keys()
            .cloned()
            .collect();
        ids.sort();
        ids
    }

    #[cfg(test)]
    pub(crate) fn insert_running_app_for_test(&self, app_id: &str, kind: AppKind) {
        let entry = ManagedAppEntry {
            app_id: app_id.to_string(),
            kind,
            serve_mode: ServeMode::DevServer,
            driver: None,
            handle_id: None,
            extra_handles: Vec::new(),
            graceful_close_timeout: Duration::from_secs(2),
            root_pid: 0,
            origin: None,
            runner_pid: None,
            runner_stop: None,
            runner_task: None,
            overlay_pid: None,
            overlay_stop: None,
            overlay_task: None,
            generation: self.next_generation.fetch_add(1, Ordering::Relaxed) + 1,
            backend_watch_stop: CancellationToken::new(),
            backend_watch_task: None,
        };
        self.apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(app_id.to_string(), entry);
    }

    pub fn app_state_snapshot(&self, app_id: &str) -> Option<(ServeMode, bool)> {
        let guard = self
            .apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .get(app_id)
            .map(|e| (e.serve_mode, e.runner_pid.is_some() || e.overlay_pid.is_some()))
    }

    pub fn app_runtime_info(
        &self,
        app_id: &str,
    ) -> Option<(AppKind, ServeMode, Option<String>, u32)> {
        let guard = self
            .apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .get(app_id)
            .map(|e| (e.kind, e.serve_mode, e.origin.clone(), e.root_pid))
    }

    pub fn current_serve_mode(&self, app_id: &str) -> Option<ServeMode> {
        self.apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(app_id)
            .map(|e| e.serve_mode)
    }

    pub async fn running_app_pids(&self, app_id: &str) -> Vec<u32> {
        let (entry_driver, handle_id) = {
            let guard = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.get(app_id) {
                Some(entry) => (entry.driver.clone(), entry.handle_id.clone()),
                None => (None, None),
            }
        };
        let driver = entry_driver.or_else(|| self.default_driver());
        let (Some(driver), Some(handle_id)) = (driver, handle_id) else {
            return Vec::new();
        };
        driver.list_pids(&handle_id).await.unwrap_or_default()
    }

    pub fn record_log_line(&self, app_id: &str, line: impl Into<String>) {
        let mut buffers = self
            .log_buffers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ring = buffers.entry(app_id.to_string()).or_default();
        if ring.len() >= MAX_LOG_BUFFER_LINES {
            ring.pop_front();
        }
        ring.push_back(line.into());
    }

    pub fn clear_app_data(&self, app_id: &str) {
        self.log_buffers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(app_id);
        self.byok_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(app_id);
    }

    pub fn cancel_in_flight_launch(&self, app_id: &str) {
        if let Some(tok) = self
            .in_flight_cancels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(app_id)
            .cloned()
        {
            tok.cancel();
        }
    }

    pub fn begin_delete(&self, app_id: &str) -> DeleteAppGuard<'_> {
        self.deleting_apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(app_id.to_string());
        self.cancel_in_flight_launch(app_id);
        DeleteAppGuard {
            supervisor: self,
            app_id: app_id.to_string(),
        }
    }

    pub fn is_deleting(&self, app_id: &str) -> bool {
        self.deleting_apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(app_id)
    }

    pub fn app_launch_lock(&self, app_id: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self
            .launch_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            locks
                .entry(app_id.to_string())
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    pub(super) fn register_in_flight_cancel(
        &self,
        app_id: &str,
        token: CancellationToken,
    ) -> InFlightCancelGuard<'_> {
        self.in_flight_cancels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(app_id.to_string(), token);
        InFlightCancelGuard {
            supervisor: self,
            app_id: app_id.to_string(),
        }
    }
}

pub struct DeleteAppGuard<'a> {
    supervisor: &'a ManagedAppSupervisor,
    app_id: String,
}

impl Drop for DeleteAppGuard<'_> {
    fn drop(&mut self) {
        self.supervisor
            .deleting_apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.app_id);
    }
}

pub(super) struct InFlightCancelGuard<'a> {
    supervisor: &'a ManagedAppSupervisor,
    app_id: String,
}

impl Drop for InFlightCancelGuard<'_> {
    fn drop(&mut self) {
        self.supervisor
            .in_flight_cancels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.app_id);
    }
}

pub(crate) fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Returns `true` only when `target` lies inside `sandbox_dir`, no existing
/// component between `sandbox_dir` and `target` (inclusive) is a symlink or
/// NTFS reparse point, and `target` canonicalizes inside `sandbox_dir` as a
/// regular file.
pub(crate) fn is_safe_file_within(sandbox_dir: &Path, target: &Path) -> bool {
    let Ok(sb_meta) = fs::symlink_metadata(sandbox_dir) else {
        return false;
    };
    if is_reparse_or_symlink(&sb_meta) || !sb_meta.is_dir() {
        return false;
    }
    let Ok(rel) = target.strip_prefix(sandbox_dir) else {
        return false;
    };
    let mut cur = sandbox_dir.to_path_buf();
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(seg) => {
                cur.push(seg);
                let Ok(meta) = fs::symlink_metadata(&cur) else {
                    return false;
                };
                if is_reparse_or_symlink(&meta) {
                    return false;
                }
            }
            std::path::Component::CurDir => {}
            _ => return false,
        }
    }
    let Ok(target_meta) = fs::symlink_metadata(target) else {
        return false;
    };
    if is_reparse_or_symlink(&target_meta) || !target_meta.is_file() {
        return false;
    }
    let (Ok(canon_sb), Ok(canon_target)) =
        (fs::canonicalize(sandbox_dir), fs::canonicalize(target))
    else {
        return false;
    };
    canon_target.starts_with(&canon_sb)
}

pub(crate) fn webview2_user_data_dir(sandbox_dir: &Path) -> PathBuf {
    sandbox_dir.join("webview2")
}

pub fn load_and_normalize_manifest(
    sandbox_dir: &Path,
    app_id: &str,
) -> Result<FictilManifest, String> {
    let sandbox_manifest = sandbox_dir.join("fictil.manifest.json");
    if !is_safe_file_within(sandbox_dir, &sandbox_manifest) {
        return Err(format!(
            "no safe fictil.manifest.json found for app '{app_id}'"
        ));
    }

    let raw = fs::read_to_string(&sandbox_manifest)
        .map_err(|e| format!("failed to read manifest {}: {e}", sandbox_manifest.display()))?;
    let mut manifest: FictilManifest = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("failed to parse manifest {}: {e}", sandbox_manifest.display()))?;
    let id_changed = manifest.id != app_id;
    if id_changed {
        manifest.id = app_id.to_string();
    }
    manifest
        .validate()
        .map_err(|e| format!("invalid manifest {}: {e}", sandbox_manifest.display()))?;
    if id_changed {
        manifest
            .save(&sandbox_manifest)
            .map_err(|e| format!("failed to normalize manifest: {e}"))?;
    }
    Ok(manifest)
}

pub(super) fn insert_env_case_insensitive(
    target: &mut HashMap<String, String>,
    key: &str,
    value: String,
) {
    if let Some(old_key) = target
        .keys()
        .find(|existing| existing.eq_ignore_ascii_case(key))
        .cloned()
    {
        target.remove(&old_key);
    }
    target.insert(key.to_string(), value);
}

pub(super) fn merge_command_env(
    cmd_env: &BTreeMap<String, String>,
    overrides: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut env = HashMap::new();
    for (k, v) in cmd_env {
        if fictil_core::is_protected_manifest_env_key(k) {
            continue;
        }
        if overrides.keys().any(|ok| ok.eq_ignore_ascii_case(k)) {
            continue;
        }
        env.insert(k.clone(), v.clone());
    }
    env
}

pub(super) fn redact_error_with_byok(
    redactor: &fictil_core::SecretRedactor,
    input: &str,
) -> String {
    redact_byok_token_patterns(&redactor.redact(input))
}
