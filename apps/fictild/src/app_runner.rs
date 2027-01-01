use crate::window_hub::WindowHub;
use fictil_agent::{
    ensure_plain_userdata_dirs, is_safe_manifest_start_command, matches_approved_start,
    resolve_trusted_runtime_stem, wait_for_visible_window, AgentError, ApprovalDecision,
    ApprovalPrompter, ApprovalRequest, PolicyDecision, ToolPolicyGate,
};
use fictil_core::{
    is_protected_manifest_env_key, AiProviderKind, AppKind, AppState, FictilManifest, FictilRoot,
    ReadinessSpec, SecretRedactor, SecretStore, Settings, REDACTED_PLACEHOLDER,
};
use fictil_gateway::{
    ByokLease, ByokProxyConfig, ByokUpstreamConfig, GatewayError, GatewayServer, UpstreamTarget,
};
use fictil_sandbox::{
    strip_ansi_escapes, CommandSpec, LaunchSpec, PortBroker, RunningSandboxHandle, SandboxContext,
    SandboxDriver, SandboxError, SandboxHandleId, WinUserlandSandbox,
};
use fictil_window::{find_top_level_window_for_pids, BorderStyle};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const MAX_LOG_BUFFER_LINES: usize = 500;
const DEFAULT_LOG_TAIL_LINES: usize = 200;
const MAX_LOG_READ_BYTES: u64 = 512 * 1024;
const EXIT_WATCH_POLL_INTERVAL: Duration = Duration::from_millis(250);
const READINESS_EXIT_POLL_INTERVAL: Duration = Duration::from_millis(100);
const RUNNER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
const DEFAULT_BUILD_TIMEOUT: Duration = Duration::from_secs(300);
const DEFAULT_SETUP_TIMEOUT: Duration = Duration::from_secs(300);
const BYOK_MARKER_FILE: &str = "byok_enabled";
const OVERSIZED_LOG_LINE_PLACEHOLDER: &str =
    "...[single log line exceeded tail buffer; omitted for secret safety]...";
const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";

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

struct ManagedAppEntry {
    app_id: String,
    kind: AppKind,
    serve_mode: ServeMode,
    handle_id: Option<SandboxHandleId>,
    root_pid: u32,
    origin: Option<String>,
    runner_pid: Option<u32>,
    runner_stop: Option<CancellationToken>,
    runner_task: Option<JoinHandle<()>>,
    overlay_pid: Option<u32>,
    overlay_stop: Option<CancellationToken>,
    overlay_task: Option<JoinHandle<()>>,
    generation: u64,
    backend_watch_stop: CancellationToken,
    backend_watch_task: Option<JoinHandle<()>>,
}

struct ExistingAppSnapshot {
    kind: AppKind,
    serve_mode: ServeMode,
    handle_id: Option<SandboxHandleId>,
    root_pid: u32,
    origin: Option<String>,
    runner_pid: Option<u32>,
    overlay_pid: Option<u32>,
    generation: u64,
}

struct DenyAllPrompter;

#[async_trait::async_trait]
impl ApprovalPrompter for DenyAllPrompter {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError> {
        Err(AgentError::ApprovalDenied(req.raw_command))
    }
}

pub struct ManagedAppSupervisor {
    driver: StdRwLock<Option<Arc<WinUserlandSandbox>>>,
    gateway: Arc<GatewayHolder>,
    daemon_pipe: String,
    shutdown_token: CancellationToken,
    shutting_down: AtomicBool,
    next_generation: AtomicU64,
    apps: StdMutex<HashMap<String, ManagedAppEntry>>,
    deleting_apps: StdMutex<HashSet<String>>,
    in_flight_cancels: StdMutex<HashMap<String, CancellationToken>>,
    launch_locks: StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    byok_tokens: StdMutex<HashMap<String, Vec<String>>>,
    log_buffers: StdMutex<HashMap<String, VecDeque<String>>>,
}

impl ManagedAppSupervisor {
    pub fn new(
        initial_driver: Option<Arc<WinUserlandSandbox>>,
        gateway: Arc<GatewayHolder>,
        daemon_pipe: String,
        shutdown_token: CancellationToken,
    ) -> Self {
        Self {
            driver: StdRwLock::new(initial_driver),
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

    pub fn set_driver(&self, driver: Arc<WinUserlandSandbox>) {
        let inherit_proxy = driver.current_settings().inherit_system_proxy;
        self.gateway.set_inherit_system_proxy(inherit_proxy);
        *self
            .driver
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(driver);
    }

    pub fn driver(&self) -> Option<Arc<WinUserlandSandbox>> {
        self.driver
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn update_settings(&self, next: Settings) {
        self.gateway
            .set_inherit_system_proxy(next.inherit_system_proxy);
        if let Some(driver) = self.driver() {
            driver.update_settings(next);
        }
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
            handle_id: None,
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

    pub fn app_runtime_info(&self, app_id: &str) -> Option<(AppKind, ServeMode, Option<String>, u32)> {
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
        let handle_id = self
            .apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(app_id)
            .and_then(|e| e.handle_id.clone());
        let (Some(driver), Some(handle_id)) = (self.driver(), handle_id) else {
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

    pub fn byok_marker_path(root: &FictilRoot, app_id: &str) -> Result<PathBuf, String> {
        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        Ok(sandbox_dir.join(".fictil").join(BYOK_MARKER_FILE))
    }

    pub fn is_byok_enabled(&self, root: &FictilRoot, app_id: &str) -> bool {
        if self.gateway.has_byok_token(app_id) {
            return true;
        }
        Self::byok_marker_path(root, app_id)
            .map(|p| p.is_file())
            .unwrap_or(false)
    }

    pub fn enable_byok_proxy(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
    ) -> Result<ByokLease, String> {
        let marker = Self::byok_marker_path(root, app_id)?;
        let upstream = build_byok_upstream_config(root, settings)?;

        let lease = self.gateway.issue_byok_token(app_id, upstream)?;
        if let Some(parent) = marker.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create .fictil directory: {e}"))?;
        }
        if let Err(err) = fs::write(&marker, b"1") {
            self.gateway.revoke_byok_token(app_id);
            return Err(format!("failed to persist BYOK marker: {err}"));
        }

        {
            let mut tokens_map = self
                .byok_tokens
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let history = tokens_map.entry(app_id.to_string()).or_default();
            if !history.iter().any(|existing| existing == &lease.token) {
                history.push(lease.token.clone());
            }
        }
        Ok(lease)
    }

    pub fn sync_byok_upstreams(&self, root: &FictilRoot, settings: &Settings) -> Result<(), String> {
        let upstream = build_byok_upstream_config(root, settings)?;
        self.gateway.update_all_byok_upstreams(upstream)
    }

    pub fn get_or_enable_byok_proxy(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
    ) -> Result<ByokLease, String> {
        if self.gateway.has_byok_token(app_id) {
            let cached = self
                .byok_tokens
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(app_id)
                .and_then(|list| list.last().cloned());
            if let Some(token) = cached {
                let upstream = build_byok_upstream_config(root, settings)?;
                self.gateway.update_byok_upstream(app_id, upstream)?;
                return Ok(ByokLease {
                    app_id: app_id.to_string(),
                    token,
                    base_url: format!(
                        "http://127.0.0.1:{}/v1/byok/{app_id}",
                        self.gateway.port()
                    ),
                });
            }
        }
        self.enable_byok_proxy(root, settings, app_id)
    }

    pub fn revoke_byok_proxy(&self, root: &FictilRoot, app_id: &str) {
        self.gateway.revoke_byok_token(app_id);
        // Retain issued tokens in `self.byok_tokens` until `delete_app` so
        // historical log reads continue redacting revoked tokens.
        if let Ok(marker) = Self::byok_marker_path(root, app_id) {
            if marker.exists() {
                let _ = fs::remove_file(marker);
            }
        }
    }

    pub fn build_redactor_for_app(&self, root: &FictilRoot, app_id: &str) -> SecretRedactor {
        let mut secrets = Vec::new();
        if let Ok(app_secrets_path) = root.try_app_secrets_path(app_id) {
            if let Ok(map) = SecretStore::load_all(&app_secrets_path) {
                secrets.extend(map.into_values());
            }
        }
        if let Ok(global_map) = SecretStore::load_all(&root.secrets_path()) {
            secrets.extend(global_map.into_values());
        }
        if let Some(tokens) = self
            .byok_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(app_id)
            .cloned()
        {
            secrets.extend(tokens);
        }
        SecretRedactor::new(secrets)
    }

    pub fn redact_text(&self, root: &FictilRoot, app_id: &str, text: &str) -> String {
        let scrubbed = self.build_redactor_for_app(root, app_id).redact(text);
        redact_byok_token_patterns(&scrubbed)
    }

    pub fn get_app_logs(
        &self,
        root: &FictilRoot,
        app_id: &str,
        tail: Option<usize>,
    ) -> Result<Vec<String>, String> {
        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        let log_path = sandbox_dir.join(".fictil").join("logs").join("app.log");
        let limit = tail
            .unwrap_or(DEFAULT_LOG_TAIL_LINES)
            .clamp(1, MAX_LOG_BUFFER_LINES);
        let redactor = self.build_redactor_for_app(root, app_id);

        let file_lines =
            read_log_lines_redacted(&sandbox_dir, &log_path, &redactor, MAX_LOG_BUFFER_LINES);
        if !file_lines.is_empty() {
            {
                let mut buffers = self
                    .log_buffers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let ring = buffers.entry(app_id.to_string()).or_default();
                ring.clear();
                for line in &file_lines {
                    ring.push_back(line.clone());
                }
            }
            let start = file_lines.len().saturating_sub(limit);
            return Ok(file_lines[start..].to_vec());
        }

        let buffers = self
            .log_buffers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(ring) = buffers.get(app_id) else {
            return Ok(Vec::new());
        };
        let start = ring.len().saturating_sub(limit);
        Ok(ring
            .iter()
            .skip(start)
            .map(|line| strip_ansi_escapes(&redact_byok_token_patterns(&redactor.redact(line))))
            .collect())
    }

    pub async fn adopt_running(
        self: &Arc<Self>,
        app_id: String,
        kind: AppKind,
        driver: Arc<WinUserlandSandbox>,
        handle: RunningSandboxHandle,
    ) -> Result<Option<String>, String> {
        if self.is_shutting_down() {
            let _ = driver.terminate_tree(&handle.id).await;
            self.gateway.remove_route(&app_id);
            return Err("daemon is shutting down".into());
        }

        let origin = match kind {
            AppKind::Web | AppKind::Service => {
                let port = handle.port.ok_or_else(|| {
                    format!("web app '{app_id}' launched without an allocated loopback port")
                })?;
                if let Err(err) = self
                    .gateway
                    .set_route(&app_id, UpstreamTarget::HttpBackend { port })
                {
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err(err);
                }
                Some(GatewayServer::app_origin(&app_id))
            }
            AppKind::NativeGui | AppKind::Cli => None,
        };

        let adopt_res = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.is_shutting_down() {
                Err("daemon is shutting down".to_string())
            } else if self.is_deleting(&app_id) {
                Err(format!("app '{app_id}' is being deleted"))
            } else {
                let generation = self.next_generation.fetch_add(1, Ordering::SeqCst);
                let backend_watch_stop = CancellationToken::new();
                let watch_task = self.spawn_backend_watcher(
                    app_id.clone(),
                    generation,
                    Arc::clone(&driver),
                    handle.id.clone(),
                    backend_watch_stop.clone(),
                );
                let serve_mode = match kind {
                    AppKind::Web | AppKind::Service => ServeMode::DevServer,
                    AppKind::NativeGui | AppKind::Cli => ServeMode::NativeGui,
                };
                let entry = ManagedAppEntry {
                    app_id: app_id.clone(),
                    kind,
                    serve_mode,
                    handle_id: Some(handle.id.clone()),
                    root_pid: handle.root_pid,
                    origin: origin.clone(),
                    runner_pid: None,
                    runner_stop: None,
                    runner_task: None,
                    overlay_pid: None,
                    overlay_stop: None,
                    overlay_task: None,
                    generation,
                    backend_watch_stop,
                    backend_watch_task: Some(watch_task),
                };
                Ok(apps.insert(app_id.clone(), entry))
            }
        };

        let previous = match adopt_res {
            Ok(prev) => prev,
            Err(err_msg) => {
                let _ = driver.terminate_tree(&handle.id).await;
                self.gateway.remove_route(&app_id);
                return Err(err_msg);
            }
        };

        if let Some(prev) = previous {
            cleanup_entry(driver.as_ref(), prev).await;
        }

        Ok(origin)
    }

    pub async fn launch_app(
        self: &Arc<Self>,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
        app_state: Option<AppState>,
        open_window: bool,
        force_dev_mode: bool,
        window_hub: &WindowHub,
    ) -> Result<LaunchOutcome, String> {
        if self.is_shutting_down() {
            return Err("daemon is shutting down".into());
        }
        let driver = self
            .driver()
            .ok_or_else(|| "fictil_root is not configured".to_string())?;

        let launch_lock = self.app_launch_lock(app_id);
        let _guard = launch_lock.lock().await;

        if self.is_shutting_down() {
            return Err("daemon is shutting down".into());
        }
        if self.is_deleting(app_id) {
            return Err(format!("app '{app_id}' is being deleted"));
        }

        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        if !sandbox_dir.is_dir() {
            return Err(format!("sandbox not found for app '{app_id}'"));
        }
        let manifest = load_and_normalize_manifest(&sandbox_dir, app_id)?;

        // Check whether an instance of this app is already running.
        let existing = {
            let guard = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(app_id).map(|e| ExistingAppSnapshot {
                kind: e.kind,
                serve_mode: e.serve_mode,
                handle_id: e.handle_id.clone(),
                root_pid: e.root_pid,
                origin: e.origin.clone(),
                runner_pid: e.runner_pid,
                overlay_pid: e.overlay_pid,
                generation: e.generation,
            })
        };

        if let Some(snap) = existing {
            if snap.serve_mode == ServeMode::StaticDist {
                let mut runner_pid = snap.runner_pid;
                if open_window && runner_pid.is_none() {
                    let origin_url = snap
                        .origin
                        .clone()
                        .unwrap_or_else(|| GatewayServer::app_origin(app_id));
                    let (spawned_pid, stop_token, watch_task) = self.spawn_runner_window(
                        app_id,
                        snap.generation,
                        &manifest,
                        &sandbox_dir,
                        &origin_url,
                        settings,
                    )?;
                    let unattached = {
                        let mut guard = self
                            .apps
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        match guard.get_mut(app_id) {
                            Some(entry)
                                if entry.generation == snap.generation
                                    && !self.is_shutting_down() =>
                            {
                                entry.runner_pid = Some(spawned_pid);
                                entry.runner_stop = Some(stop_token);
                                entry.runner_task = Some(watch_task);
                                None
                            }
                            _ => Some((stop_token, watch_task)),
                        }
                    };
                    if let Some((stop_tok, task)) = unattached {
                        stop_tok.cancel();
                        let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
                    } else {
                        runner_pid = Some(spawned_pid);
                    }
                } else if open_window && snap.kind == AppKind::Web && runner_pid.is_some() {
                    if let Err(err) = window_hub.focus_window(app_id).await {
                        eprintln!("fictild: failed to focus runner window for '{app_id}': {err}");
                    }
                }
                return Ok(LaunchOutcome {
                    app_id: app_id.to_string(),
                    kind: snap.kind,
                    origin: snap.origin,
                    runner_pid,
                    root_pid: 0,
                    serve_mode: ServeMode::StaticDist,
                    surface: None,
                    widget_focused: false,
                });
            }

            let alive_pids = match snap.handle_id.as_ref() {
                Some(hid) => driver.list_pids(hid).await.ok(),
                None => None,
            };
            let alive = alive_pids.as_ref().is_some_and(|pids| !pids.is_empty());
            if alive {
                let mut runner_pid = snap.runner_pid;
                if open_window && snap.kind == AppKind::NativeGui {
                    if let Some(pids) = alive_pids.as_deref() {
                        let pids_owned = pids.to_vec();
                        let found_hwnd = tokio::task::spawn_blocking(move || {
                            focus_visible_window_for_pids(&pids_owned);
                            find_top_level_window_for_pids(&pids_owned)
                        })
                        .await
                        .ok()
                        .flatten();
                        if snap.overlay_pid.is_none() {
                            if let Some(hwnd) = found_hwnd {
                                if let Ok((ov_pid, ov_stop, ov_task)) =
                                    self.spawn_overlay_runner(app_id, snap.generation, hwnd, settings)
                                {
                                    let unattached = {
                                        let mut guard = self
                                            .apps
                                            .lock()
                                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                                        match guard.get_mut(app_id) {
                                            Some(entry)
                                                if entry.generation == snap.generation
                                                    && !self.is_shutting_down() =>
                                            {
                                                entry.overlay_pid = Some(ov_pid);
                                                entry.overlay_stop = Some(ov_stop);
                                                entry.overlay_task = Some(ov_task);
                                                None
                                            }
                                            _ => Some((ov_stop, ov_task)),
                                        }
                                    };
                                    if let Some((stop_tok, task)) = unattached {
                                        stop_tok.cancel();
                                        let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task)
                                            .await;
                                    }
                                }
                            }
                        }
                    }
                }
                if open_window && snap.kind == AppKind::Web {
                    if runner_pid.is_none() {
                        let origin_url = snap
                            .origin
                            .clone()
                            .unwrap_or_else(|| GatewayServer::app_origin(app_id));
                        let (spawned_pid, stop_token, watch_task) = self.spawn_runner_window(
                            app_id,
                            snap.generation,
                            &manifest,
                            &sandbox_dir,
                            &origin_url,
                            settings,
                        )?;
                        let unattached = {
                            let mut guard = self
                                .apps
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            match guard.get_mut(app_id) {
                                Some(entry)
                                    if entry.generation == snap.generation
                                        && !self.is_shutting_down() =>
                                {
                                    entry.runner_pid = Some(spawned_pid);
                                    entry.runner_stop = Some(stop_token);
                                    entry.runner_task = Some(watch_task);
                                    None
                                }
                                _ => Some((stop_token, watch_task)),
                            }
                        };
                        if let Some((stop_tok, task)) = unattached {
                            stop_tok.cancel();
                            let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
                        } else {
                            runner_pid = Some(spawned_pid);
                        }
                    } else if let Err(err) = window_hub.focus_window(app_id).await {
                        eprintln!("fictild: failed to focus runner window for '{app_id}': {err}");
                    }
                }
                return Ok(LaunchOutcome {
                    app_id: app_id.to_string(),
                    kind: snap.kind,
                    origin: snap.origin,
                    runner_pid,
                    root_pid: snap.root_pid,
                    serve_mode: snap.serve_mode,
                    surface: None,
                    widget_focused: false,
                });
            }

            // Stale entry whose backend exited before the watcher pruned it.
            let stale = {
                let mut guard = self
                    .apps
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match guard.get(app_id) {
                    Some(entry) if entry.generation == snap.generation => guard.remove(app_id),
                    _ => None,
                }
            };
            if let Some(entry) = stale {
                self.gateway.remove_route(app_id);
                cleanup_entry(driver.as_ref(), entry).await;
            }
        }

        // Fast path: Installed web apps with an existing safe staticDist/index.html serve
        // directly from fictil-gateway with zero dev-server child process.
        if !force_dev_mode && app_state == Some(AppState::Installed) && manifest.kind == AppKind::Web
        {
            if let Some(static_dist) = manifest.build.as_ref().and_then(|b| b.static_dist_trimmed()) {
                if let Ok(dist_dir) = resolve_safe_static_dist(&sandbox_dir, static_dist) {
                    self.gateway
                        .set_route(app_id, UpstreamTarget::StaticDir { path: dist_dir })?;
                    let origin = GatewayServer::app_origin(app_id);
                    let generation = self.next_generation.fetch_add(1, Ordering::SeqCst);
                    let mut runner_pid = None;
                    let mut runner_stop = None;
                    let mut runner_task = None;

                    if open_window {
                        match self.spawn_runner_window(
                            app_id,
                            generation,
                            &manifest,
                            &sandbox_dir,
                            &origin,
                            settings,
                        ) {
                            Ok((pid, stop_tok, task)) => {
                                runner_pid = Some(pid);
                                runner_stop = Some(stop_tok);
                                runner_task = Some(task);
                            }
                            Err(err) => {
                                self.gateway.remove_route(app_id);
                                return Err(err);
                            }
                        }
                    }

                    let insert_res = {
                        let mut apps = self
                            .apps
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if self.is_shutting_down() || self.is_deleting(app_id) {
                            Err((runner_stop, runner_task))
                        } else {
                            let entry = ManagedAppEntry {
                                app_id: app_id.to_string(),
                                kind: AppKind::Web,
                                serve_mode: ServeMode::StaticDist,
                                handle_id: None,
                                root_pid: 0,
                                origin: Some(origin.clone()),
                                runner_pid,
                                runner_stop,
                                runner_task,
                                overlay_pid: None,
                                overlay_stop: None,
                                overlay_task: None,
                                generation,
                                backend_watch_stop: CancellationToken::new(),
                                backend_watch_task: None,
                            };
                            Ok(apps.insert(app_id.to_string(), entry))
                        }
                    };

                    return match insert_res {
                        Ok(previous) => {
                            if let Some(prev) = previous {
                                cleanup_entry(driver.as_ref(), prev).await;
                            }
                            Ok(LaunchOutcome {
                                app_id: app_id.to_string(),
                                kind: AppKind::Web,
                                origin: Some(origin),
                                runner_pid,
                                root_pid: 0,
                                serve_mode: ServeMode::StaticDist,
                                surface: None,
                                widget_focused: false,
                            })
                        }
                        Err((stop_tok, task)) => {
                            self.gateway.remove_route(app_id);
                            if let Some(stop_tok) = stop_tok {
                                stop_tok.cancel();
                            }
                            if let Some(task) = task {
                                let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
                            }
                            Err(if self.is_shutting_down() {
                                "daemon is shutting down".into()
                            } else {
                                "launch cancelled".into()
                            })
                        }
                    };
                }
            }
        }

        let (handle, cancel) = self
            .start_backend_and_wait_ready(root, settings, driver.as_ref(), app_id, &sandbox_dir, &manifest)
            .await?;
        let _cancel_guard = self.register_in_flight_cancel(app_id, cancel.clone());

        let (origin, serve_mode) = match manifest.kind {
            AppKind::Web | AppKind::Service => {
                let Some(port) = handle.port else {
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err("web app launched without an allocated loopback port".into());
                };
                if let Err(err) = self
                    .gateway
                    .set_route(app_id, UpstreamTarget::HttpBackend { port })
                {
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err(err);
                }
                (Some(GatewayServer::app_origin(app_id)), ServeMode::DevServer)
            }
            AppKind::NativeGui | AppKind::Cli => (None, ServeMode::NativeGui),
        };

        let generation = self.next_generation.fetch_add(1, Ordering::SeqCst);
        let mut runner_pid = None;
        let mut runner_stop = None;
        let mut runner_task = None;
        let mut overlay_pid = None;
        let mut overlay_stop = None;
        let mut overlay_task = None;

        if open_window && manifest.kind == AppKind::Web {
            let origin_url = origin
                .clone()
                .unwrap_or_else(|| GatewayServer::app_origin(app_id));
            match self.spawn_runner_window(
                app_id,
                generation,
                &manifest,
                &sandbox_dir,
                &origin_url,
                settings,
            ) {
                Ok((pid, stop_tok, task)) => {
                    runner_pid = Some(pid);
                    runner_stop = Some(stop_tok);
                    runner_task = Some(task);
                }
                Err(err) => {
                    self.gateway.remove_route(app_id);
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err(err);
                }
            }
        } else if open_window && manifest.kind == AppKind::NativeGui {
            let pids = driver.list_pids(&handle.id).await.unwrap_or_default();
            let target_hwnd = tokio::task::spawn_blocking(move || find_top_level_window_for_pids(&pids))
                .await
                .ok()
                .flatten();
            if let Some(hwnd) = target_hwnd {
                match self.spawn_overlay_runner(app_id, generation, hwnd, settings) {
                    Ok((pid, stop_tok, task)) => {
                        overlay_pid = Some(pid);
                        overlay_stop = Some(stop_tok);
                        overlay_task = Some(task);
                    }
                    Err(err) => {
                        eprintln!("fictild: failed to spawn overlay runner for '{app_id}': {err}");
                    }
                }
            }
        }

        // Re-check shutdown/cancel/delete WHILE holding `self.apps.lock()` so a
        // racing `shutdown_all()` or `stop_app()`/`delete_app()` can never miss this entry.
        let insert_res = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if cancel.is_cancelled() || self.is_shutting_down() || self.is_deleting(app_id) {
                Err((runner_stop, runner_task, overlay_stop, overlay_task))
            } else {
                let backend_watch_stop = CancellationToken::new();
                let backend_watch_task = self.spawn_backend_watcher(
                    app_id.to_string(),
                    generation,
                    Arc::clone(&driver),
                    handle.id.clone(),
                    backend_watch_stop.clone(),
                );
                let entry = ManagedAppEntry {
                    app_id: app_id.to_string(),
                    kind: manifest.kind,
                    serve_mode,
                    handle_id: Some(handle.id.clone()),
                    root_pid: handle.root_pid,
                    origin: origin.clone(),
                    runner_pid,
                    runner_stop,
                    runner_task,
                    overlay_pid,
                    overlay_stop,
                    overlay_task,
                    generation,
                    backend_watch_stop,
                    backend_watch_task: Some(backend_watch_task),
                };
                Ok(apps.insert(app_id.to_string(), entry))
            }
        };

        match insert_res {
            Ok(previous) => {
                if let Some(prev) = previous {
                    cleanup_entry(driver.as_ref(), prev).await;
                }
                Ok(LaunchOutcome {
                    app_id: app_id.to_string(),
                    kind: manifest.kind,
                    origin,
                    runner_pid,
                    root_pid: handle.root_pid,
                    serve_mode,
                    surface: None,
                    widget_focused: false,
                })
            }
            Err((stop_tok, task, ov_stop, ov_task)) => {
                self.gateway.remove_route(app_id);
                if let Some(stop_tok) = stop_tok {
                    stop_tok.cancel();
                }
                if let Some(ov_stop) = ov_stop {
                    ov_stop.cancel();
                }
                if let Some(task) = task {
                    let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
                }
                if let Some(task) = ov_task {
                    let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
                }
                let _ = driver.terminate_tree(&handle.id).await;
                Err(if self.is_shutting_down() {
                    "daemon is shutting down".into()
                } else {
                    "launch cancelled".into()
                })
            }
        }
    }

    pub async fn ensure_dev_mode(
        self: &Arc<Self>,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
    ) -> Result<(ServeMode, bool), String> {
        if self.is_shutting_down() {
            return Err("daemon is shutting down".into());
        }
        let driver = self
            .driver()
            .ok_or_else(|| "fictil_root is not configured".to_string())?;
        let launch_lock = self.app_launch_lock(app_id);
        let _guard = launch_lock.lock().await;

        if self.is_shutting_down() {
            return Err("daemon is shutting down".into());
        }
        if self.is_deleting(app_id) {
            return Err(format!("app '{app_id}' is being deleted"));
        }

        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        if !sandbox_dir.is_dir() {
            return Err(format!("sandbox not found for app '{app_id}'"));
        }
        let manifest = load_and_normalize_manifest(&sandbox_dir, app_id)?;
        if manifest.kind == AppKind::NativeGui {
            return Ok((ServeMode::NativeGui, false));
        }

        if self.is_shutting_down() {
            return Err("daemon is shutting down".into());
        }
        if self.is_deleting(app_id) {
            return Err(format!("app '{app_id}' is being deleted"));
        }

        let snapshot = {
            let apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            apps.get(app_id)
                .map(|e| (e.serve_mode, e.generation, e.handle_id.clone()))
        };

        match snapshot {
            Some((ServeMode::DevServer, generation, Some(hid))) => {
                if driver.list_pids(&hid).await.is_ok_and(|p| !p.is_empty()) {
                    return Ok((ServeMode::DevServer, false));
                }
                // Stale DevServer entry whose backend exited before the watcher pruned it:
                // start a fresh dev backend and swap it in without closing an open runner window.
                let (handle, cancel) = match self
                    .start_backend_and_wait_ready(
                        root,
                        settings,
                        driver.as_ref(),
                        app_id,
                        &sandbox_dir,
                        &manifest,
                    )
                    .await
                {
                    Ok(pair) => pair,
                    Err(err) => {
                        let stale = {
                            let mut apps = self
                                .apps
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            match apps.get(app_id) {
                                Some(entry)
                                    if entry.generation == generation
                                        && entry.handle_id.as_ref() == Some(&hid) =>
                                {
                                    apps.remove(app_id)
                                }
                                _ => None,
                            }
                        };
                        if let Some(entry) = stale {
                            self.gateway.remove_route(app_id);
                            cleanup_entry(driver.as_ref(), entry).await;
                        }
                        return Err(err);
                    }
                };
                let _cancel_guard = self.register_in_flight_cancel(app_id, cancel.clone());
                let Some(port) = handle.port else {
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err("web app launched without an allocated loopback port".into());
                };
                if let Err(err) = self
                    .gateway
                    .set_route(app_id, UpstreamTarget::HttpBackend { port })
                {
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err(err);
                }
                let swapped = {
                    let mut apps = self
                        .apps
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if cancel.is_cancelled() || self.is_shutting_down() || self.is_deleting(app_id) {
                        None
                    } else if let Some(entry) = apps.get_mut(app_id) {
                        if entry.generation == generation && entry.handle_id.as_ref() == Some(&hid)
                        {
                            let old_handle = entry.handle_id.replace(handle.id.clone());
                            let old_watch_stop = std::mem::replace(
                                &mut entry.backend_watch_stop,
                                CancellationToken::new(),
                            );
                            let watch_task = self.spawn_backend_watcher(
                                app_id.to_string(),
                                generation,
                                Arc::clone(&driver),
                                handle.id.clone(),
                                entry.backend_watch_stop.clone(),
                            );
                            let old_watch_task = entry.backend_watch_task.replace(watch_task);
                            entry.root_pid = handle.root_pid;
                            Some((old_handle, old_watch_stop, old_watch_task))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                let Some((old_handle, old_watch_stop, old_watch_task)) = swapped else {
                    self.gateway.remove_route(app_id);
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err("app state changed while restarting dev_server".into());
                };
                old_watch_stop.cancel();
                if let Some(old_hid) = old_handle {
                    let _ = driver.terminate_tree(&old_hid).await;
                }
                if let Some(task) = old_watch_task {
                    task.abort();
                    let _ = task.await;
                }
                Ok((ServeMode::DevServer, false))
            }
            Some((ServeMode::NativeGui, _, _)) => Ok((ServeMode::NativeGui, false)),
            Some((ServeMode::StaticDist, generation, _)) => {
                let (handle, cancel) = self
                    .start_backend_and_wait_ready(
                        root,
                        settings,
                        driver.as_ref(),
                        app_id,
                        &sandbox_dir,
                        &manifest,
                    )
                    .await?;
                let _cancel_guard = self.register_in_flight_cancel(app_id, cancel.clone());
                let Some(port) = handle.port else {
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err("web app launched without an allocated loopback port".into());
                };
                if let Err(err) = self
                    .gateway
                    .set_route(app_id, UpstreamTarget::HttpBackend { port })
                {
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err(err);
                }

                let updated = {
                    let mut apps = self
                        .apps
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if cancel.is_cancelled() || self.is_shutting_down() || self.is_deleting(app_id) {
                        false
                    } else if let Some(entry) = apps.get_mut(app_id) {
                        if entry.generation == generation {
                            let backend_watch_stop = CancellationToken::new();
                            let watch_task = self.spawn_backend_watcher(
                                app_id.to_string(),
                                generation,
                                Arc::clone(&driver),
                                handle.id.clone(),
                                backend_watch_stop.clone(),
                            );
                            entry.serve_mode = ServeMode::DevServer;
                            entry.handle_id = Some(handle.id.clone());
                            entry.root_pid = handle.root_pid;
                            entry.backend_watch_stop = backend_watch_stop;
                            entry.backend_watch_task = Some(watch_task);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };

                if !updated {
                    self.gateway.remove_route(app_id);
                    let _ = driver.terminate_tree(&handle.id).await;
                    return Err("app state changed while upgrading to dev_server".into());
                }
                Ok((ServeMode::DevServer, true))
            }
            _ => {
                let has_static = manifest
                    .build
                    .as_ref()
                    .and_then(|b| b.static_dist_trimmed())
                    .is_some_and(|dist| resolve_safe_static_dist(&sandbox_dir, dist).is_ok());
                Ok((
                    if has_static {
                        ServeMode::StaticDist
                    } else {
                        ServeMode::DevServer
                    },
                    false,
                ))
            }
        }
    }

    pub async fn run_static_build(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
        manifest: &FictilManifest,
    ) -> Result<Result<PathBuf, String>, String> {
        self.run_static_build_with_timeout(root, settings, app_id, manifest, DEFAULT_BUILD_TIMEOUT)
            .await
    }

    pub(crate) async fn run_static_build_with_timeout(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
        manifest: &FictilManifest,
        timeout: Duration,
    ) -> Result<Result<PathBuf, String>, String> {
        let Some(build) = manifest.build.as_ref() else {
            return Err("app manifest does not define a build spec".into());
        };
        let driver = self
            .driver()
            .ok_or_else(|| "fictil_root is not configured".to_string())?;
        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        let policy = ToolPolicyGate::new(
            sandbox_dir.clone(),
            app_id.to_string(),
            Arc::new(DenyAllPrompter),
        );
        let build_cwd = validate_manifest_command_for_exec(
            root,
            &sandbox_dir,
            &policy,
            &build.cmd,
            &build.args,
            ".",
        )?;
        let Some(static_dist) = build.static_dist_trimmed() else {
            return Err("app manifest build does not define staticDist".into());
        };
        // Validate staticDist containment BEFORE executing build so untrusted manifests
        // cannot direct static serving outside workspace/.
        validate_static_dist_target_lexical(&sandbox_dir, static_dist)?;

        let extra_env = self.load_app_extra_env(root, settings, app_id)?;
        let redactor = self.build_redactor_for_app(root, app_id);
        let sandbox_ctx = SandboxContext {
            app_id: app_id.to_string(),
            sandbox_dir: sandbox_dir.clone(),
            manifest: manifest.clone(),
            settings: settings.clone(),
            extra_env,
        };
        if self.is_shutting_down() {
            return Err("daemon is shutting down".into());
        }
        let output = match driver
            .exec_command(
                &sandbox_ctx,
                CommandSpec {
                    program: PathBuf::from(&build.cmd),
                    args: build.args.clone(),
                    cwd: build_cwd,
                    env: HashMap::new(),
                    timeout,
                    hide_window: true,
                },
            )
            .await
        {
            Ok(out) => out,
            Err(err) => {
                let scrubbed =
                    redact_byok_token_patterns(&redactor.redact(&format!("build failed: {err}")));
                return Ok(Err(scrubbed));
            }
        };

        if output.exit_code != 0 {
            let combined = format_command_output(&output.stdout, &output.stderr);
            let scrubbed = redact_byok_token_patterns(&redactor.redact(&combined));
            let msg = if scrubbed.trim().is_empty() {
                format!("build exited with code {}", output.exit_code)
            } else {
                format!("build exited with code {}: {scrubbed}", output.exit_code)
            };
            return Ok(Err(msg));
        }

        match resolve_safe_static_dist(&sandbox_dir, static_dist) {
            Ok(dist_dir) => Ok(Ok(dist_dir)),
            Err(err) => Ok(Err(redact_byok_token_patterns(&redactor.redact(&err)))),
        }
    }

    /// Atomically switches an already-running `DevServer` web app to `StaticDist`
    /// and terminates its dev server tree without re-running the build.
    /// Returns `Ok(true)` when a live `DevServer` was switched, `Ok(false)` otherwise.
    pub async fn switch_running_to_static_dir(
        &self,
        app_id: &str,
        dist_dir: PathBuf,
    ) -> Result<bool, String> {
        let launch_lock = self.app_launch_lock(app_id);
        let _guard = launch_lock.lock().await;

        if self.is_shutting_down() {
            return Err("daemon is shutting down".to_string());
        }
        if self.is_deleting(app_id) {
            return Err(format!("app '{app_id}' is being deleted"));
        }

        let driver = self
            .driver()
            .ok_or_else(|| "fictil_root is not configured".to_string())?;

        let detached = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.is_shutting_down() || self.is_deleting(app_id) {
                None
            } else if let Some(entry) = apps.get_mut(app_id) {
                if entry.kind == AppKind::Web && entry.serve_mode == ServeMode::DevServer {
                    self.gateway
                        .set_route(app_id, UpstreamTarget::StaticDir { path: dist_dir })?;
                    let old_handle = entry.handle_id.take();
                    let old_watch_stop =
                        std::mem::replace(&mut entry.backend_watch_stop, CancellationToken::new());
                    let old_watch_task = entry.backend_watch_task.take();
                    entry.root_pid = 0;
                    entry.serve_mode = ServeMode::StaticDist;
                    Some((old_handle, old_watch_stop, old_watch_task))
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some((old_handle, old_watch_stop, old_watch_task)) = detached {
            old_watch_stop.cancel();
            if let Some(handle_id) = old_handle {
                let _ = driver.terminate_tree(&handle_id).await;
            }
            if let Some(task) = old_watch_task {
                task.abort();
                let _ = task.await;
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub async fn rebuild_and_switch_to_static(
        self: &Arc<Self>,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
    ) -> Result<RebuildOutcome, String> {
        let launch_lock = self.app_launch_lock(app_id);
        let _guard = launch_lock.lock().await;

        if self.is_shutting_down() {
            return Err("daemon is shutting down".to_string());
        }
        if self.is_deleting(app_id) {
            return Err(format!("app '{app_id}' is being deleted"));
        }

        let driver = self
            .driver()
            .ok_or_else(|| "fictil_root is not configured".to_string())?;
        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        if !sandbox_dir.is_dir() {
            return Err(format!("sandbox not found for app '{app_id}'"));
        }
        let manifest = load_and_normalize_manifest(&sandbox_dir, app_id)?;
        if manifest.kind != AppKind::Web || manifest.build.is_none() {
            return Ok(RebuildOutcome::NotApplicable);
        }

        let dist_dir = match self.run_static_build(root, settings, app_id, &manifest).await? {
            Ok(dir) => dir,
            Err(error) => return Ok(RebuildOutcome::FallbackToDev { error }),
        };

        // Atomically switch active route to StaticDir and terminate the dev server tree.
        let detached = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.is_shutting_down() || self.is_deleting(app_id) {
                None
            } else if let Some(entry) = apps.get_mut(app_id) {
                self.gateway
                    .set_route(app_id, UpstreamTarget::StaticDir { path: dist_dir.clone() })?;
                let old_handle = entry.handle_id.take();
                let old_watch_stop =
                    std::mem::replace(&mut entry.backend_watch_stop, CancellationToken::new());
                let old_watch_task = entry.backend_watch_task.take();
                entry.root_pid = 0;
                entry.serve_mode = ServeMode::StaticDist;
                Some((old_handle, old_watch_stop, old_watch_task))
            } else {
                None
            }
        };

        if let Some((old_handle, old_watch_stop, old_watch_task)) = detached {
            old_watch_stop.cancel();
            if let Some(handle_id) = old_handle {
                let _ = driver.terminate_tree(&handle_id).await;
            }
            if let Some(task) = old_watch_task {
                task.abort();
                let _ = task.await;
            }
            Ok(RebuildOutcome::SwitchedToStatic {
                dist_dir: dist_dir.to_string_lossy().into_owned(),
            })
        } else {
            Ok(RebuildOutcome::NotApplicable)
        }
    }

    pub async fn run_setup_commands(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
        manifest: &FictilManifest,
    ) -> Result<(), String> {
        if manifest.setup.is_empty() {
            return Ok(());
        }
        let driver = self
            .driver()
            .ok_or_else(|| "fictil_root is not configured".to_string())?;
        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        let policy = ToolPolicyGate::new(
            sandbox_dir.clone(),
            app_id.to_string(),
            Arc::new(DenyAllPrompter),
        );
        let extra_env = self.load_app_extra_env(root, settings, app_id)?;
        let redactor = self.build_redactor_for_app(root, app_id);
        let sandbox_ctx = SandboxContext {
            app_id: app_id.to_string(),
            sandbox_dir: sandbox_dir.clone(),
            manifest: manifest.clone(),
            settings: settings.clone(),
            extra_env: extra_env.clone(),
        };

        for (idx, step) in manifest.setup.iter().enumerate() {
            for key in step.env.keys() {
                if is_protected_manifest_env_key(key) {
                    return Err(format!(
                        "manifest setup[{idx}].env must not set protected environment variable {key:?}"
                    ));
                }
            }
            let cwd_rel = step.cwd.as_deref().unwrap_or(".");
            let cwd = validate_manifest_command_for_exec(
                root,
                &sandbox_dir,
                &policy,
                &step.cmd,
                &step.args,
                cwd_rel,
            )?;
            let step_env = merge_command_env(&step.env, &extra_env);
            let output = driver
                .exec_command(
                    &sandbox_ctx,
                    CommandSpec {
                        program: PathBuf::from(&step.cmd),
                        args: step.args.clone(),
                        cwd,
                        env: step_env,
                        timeout: DEFAULT_SETUP_TIMEOUT,
                        hide_window: true,
                    },
                )
                .await
                .map_err(|e| {
                    redact_byok_token_patterns(
                        &redactor.redact(&format!("setup[{idx}] failed: {e}")),
                    )
                })?;
            if output.exit_code != 0 {
                let combined = format_command_output(&output.stdout, &output.stderr);
                let scrubbed = redact_byok_token_patterns(&redactor.redact(&combined));
                return Err(format!(
                    "setup[{idx}] exited with code {}: {scrubbed}",
                    output.exit_code
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn load_app_extra_env(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
    ) -> Result<HashMap<String, String>, String> {
        let secrets_path = root
            .try_app_secrets_path(app_id)
            .map_err(|e| format!("invalid app secrets path: {e}"))?;
        let mut extra_env: HashMap<String, String> = SecretStore::load_all(&secrets_path)
            .map_err(|e| format!("failed to load app secrets: {e}"))?
            .into_iter()
            .collect();
        if self.is_byok_enabled(root, app_id) {
            let lease = self.enable_byok_proxy(root, settings, app_id)?;
            let base_url = lease.base_url.clone();
            insert_env_case_insensitive(&mut extra_env, "OPENAI_BASE_URL", lease.base_url);
            insert_env_case_insensitive(&mut extra_env, "OPENAI_API_KEY", lease.token);
            if let Ok(sandbox_dir) = root.try_sandbox_dir(app_id) {
                inject_manifest_byok_base_url_aliases(&mut extra_env, &sandbox_dir, &base_url);
            }
        }
        Ok(extra_env)
    }

    async fn start_backend_and_wait_ready(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        driver: &WinUserlandSandbox,
        app_id: &str,
        sandbox_dir: &Path,
        manifest: &FictilManifest,
    ) -> Result<(RunningSandboxHandle, CancellationToken), String> {
        // Enforce protected env-key rules, Red denials, Yellow approval matching,
        // and workspace cwd containment before launching.
        for (idx, step) in manifest.setup.iter().enumerate() {
            for key in step.env.keys() {
                if is_protected_manifest_env_key(key) {
                    return Err(format!(
                        "manifest setup[{idx}].env must not set protected environment variable {key:?}"
                    ));
                }
            }
        }
        for key in manifest.start.env.keys() {
            if is_protected_manifest_env_key(key) {
                return Err(format!(
                    "manifest start.env must not set protected environment variable {key:?}"
                ));
            }
        }
        let policy = ToolPolicyGate::new(
            sandbox_dir.to_path_buf(),
            app_id.to_string(),
            Arc::new(DenyAllPrompter),
        );
        let start_cwd_rel = manifest.start.cwd.as_deref().unwrap_or(".");
        let start_cwd = policy
            .check_read_path(start_cwd_rel)
            .map_err(|e| format!("invalid start.cwd: {e}"))?;
        let trusted_stem = resolve_trusted_runtime_stem(root, sandbox_dir, &manifest.start.cmd);
        let classify_cmd = trusted_stem
            .as_deref()
            .unwrap_or(manifest.start.cmd.as_str());
        match policy.classify_command(classify_cmd, &manifest.start.args) {
            PolicyDecision::Allow => {}
            PolicyDecision::Deny { reason } => {
                return Err(format!("launch command denied by policy: {reason}"));
            }
            PolicyDecision::RequireApproval(req) => {
                let exempt_safe_start = req.action_kind == "command_exec"
                    && trusted_stem.as_deref().is_some_and(|stem| {
                        is_safe_manifest_start_command(
                            &policy,
                            stem,
                            start_cwd_rel,
                            &manifest.start.args,
                        )
                    });
                if !exempt_safe_start && !matches_approved_start(sandbox_dir, manifest) {
                    return Err("manifest start command requires re-approval".into());
                }
            }
        }

        let extra_env = self.load_app_extra_env(root, settings, app_id)?;
        let redactor = self.build_redactor_for_app(root, app_id);
        let logs_dir = root
            .try_app_logs_dir(app_id)
            .map_err(|e| format!("invalid app logs dir: {e}"))?;
        fs::create_dir_all(&logs_dir)
            .map_err(|e| format!("failed to create app logs dir: {e}"))?;
        ensure_plain_userdata_dirs(&policy, &manifest.userdata_paths)
            .map_err(|e| e.to_string())?;
        let app_log_path = logs_dir.join("app.log");

        let launch_env = merge_command_env(&manifest.start.env, &extra_env);
        let allocate_port =
            manifest.kind == AppKind::Web || manifest_uses_port_placeholder(manifest);
        let launch_spec = LaunchSpec {
            program: PathBuf::from(&manifest.start.cmd),
            args: manifest.start.args.clone(),
            cwd: start_cwd,
            env: launch_env,
            hide_window: matches!(manifest.kind, AppKind::Web),
            allocate_port,
            log_file: Some(app_log_path.clone()),
        };
        let sandbox_ctx = SandboxContext {
            app_id: app_id.to_string(),
            sandbox_dir: sandbox_dir.to_path_buf(),
            manifest: manifest.clone(),
            settings: settings.clone(),
            extra_env,
        };

        let handle = driver
            .launch_app(&sandbox_ctx, &launch_spec)
            .await
            .map_err(|e| redactor.redact(&format!("failed to launch app: {e}")))?;

        let cancel = self.shutdown_token.child_token();
        let _cancel_guard = self.register_in_flight_cancel(app_id, cancel.clone());
        if cancel.is_cancelled() || self.is_shutting_down() || self.is_deleting(app_id) {
            let _ = driver.terminate_tree(&handle.id).await;
            return Err("launch cancelled".into());
        }

        let readiness_res = match &manifest.readiness {
            ReadinessSpec::Http { url, timeout_sec } => {
                let resolved_url = match resolve_readiness_url(url, handle.port) {
                    Ok(u) => u,
                    Err(err) => {
                        let _ = driver.terminate_tree(&handle.id).await;
                        return Err(err);
                    }
                };
                let dur = Duration::from_secs((*timeout_sec).max(1) as u64);
                wait_for_http_ready_with_exit_check(driver, &handle.id, &resolved_url, dur, &cancel)
                    .await
            }
            ReadinessSpec::Window { timeout_sec } => {
                let dur = Duration::from_secs((*timeout_sec).max(1) as u64);
                wait_for_visible_window(driver, &handle.id, dur, &cancel)
                    .await
                    .map_err(|e| e.to_string())
            }
        };

        if let Err(err) = readiness_res {
            let _ = driver.terminate_tree(&handle.id).await;
            let scrubbed_err = redact_byok_token_patterns(&redactor.redact(&err));
            let tail = read_log_lines_redacted(sandbox_dir, &app_log_path, &redactor, 40).join("\n");
            let msg = if tail.is_empty() {
                format!("app readiness failed: {scrubbed_err}")
            } else {
                format!("app readiness failed: {scrubbed_err}\n{tail}")
            };
            return Err(msg);
        }

        if cancel.is_cancelled() || self.is_shutting_down() || self.is_deleting(app_id) {
            let _ = driver.terminate_tree(&handle.id).await;
            return Err("launch cancelled".into());
        }

        Ok((handle, cancel))
    }

    /// Detaches and terminates ONLY the standalone WebView2 runner window for `app_id`,
    /// preserving any running backend process (Job Object) and gateway route so the app
    /// can transition seamlessly into Desktop Widget mode without cold-restarting.
    pub async fn detach_standalone_window(&self, app_id: &str, window_hub: &WindowHub) -> bool {
        let launch_lock = self.app_launch_lock(app_id);
        let _guard = launch_lock.lock().await;

        let detached = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(entry) = apps.get_mut(app_id) {
                if entry.runner_pid.is_some() {
                    entry.runner_pid = None;
                    let stop = entry.runner_stop.take();
                    let task = entry.runner_task.take();
                    Some((stop, task))
                } else {
                    None
                }
            } else {
                None
            }
        };

        let Some((stop_tok, task)) = detached else {
            return false;
        };
        if let Some(tok) = stop_tok {
            tok.cancel();
        }
        if let Some(task) = task {
            let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
        }
        window_hub.remove_control(app_id);
        true
    }

    pub async fn stop_app(&self, app_id: &str) -> Result<(), String> {
        // Cancel any in-flight readiness wait first so acquiring `launch_lock` is immediate.
        self.cancel_in_flight_launch(app_id);
        let launch_lock = self.app_launch_lock(app_id);
        let _guard = launch_lock.lock().await;
        self.stop_app_locked(app_id).await
    }

    pub async fn stop_app_locked(&self, app_id: &str) -> Result<(), String> {
        let entry = self
            .apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(app_id);
        self.gateway.remove_route(app_id);

        let Some(entry) = entry else {
            return Ok(());
        };
        let Some(driver) = self.driver() else {
            return Ok(());
        };
        cleanup_entry(driver.as_ref(), entry).await;
        Ok(())
    }

    pub async fn shutdown_all(&self) {
        self.begin_shutdown();
        let entries: Vec<ManagedAppEntry> = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            apps.drain().map(|(_, entry)| entry).collect()
        };
        let token_apps: Vec<String> = self
            .byok_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain()
            .map(|(app_id, _)| app_id)
            .collect();

        for app_id in token_apps {
            self.gateway.revoke_byok_token(&app_id);
        }

        let driver = self.driver();
        for entry in entries {
            self.gateway.remove_route(&entry.app_id);
            self.gateway.revoke_byok_token(&entry.app_id);
            if let Some(ref drv) = driver {
                cleanup_entry(drv.as_ref(), entry).await;
            } else {
                stop_entry_tasks_only(entry).await;
            }
        }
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

    fn register_in_flight_cancel(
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

    fn spawn_runner_window(
        self: &Arc<Self>,
        app_id: &str,
        generation: u64,
        manifest: &FictilManifest,
        sandbox_dir: &Path,
        origin_url: &str,
        settings: &Settings,
    ) -> Result<(u32, CancellationToken, JoinHandle<()>), String> {
        let runner_exe = std::env::current_exe()
            .map_err(|e| format!("failed to locate fictild executable: {e}"))?
            .with_file_name("fictil-runner.exe");
        if !runner_exe.is_file() {
            return Err(format!(
                "fictil-runner.exe not found next to fictild ({})",
                runner_exe.display()
            ));
        }
        let user_data_dir = webview2_user_data_dir(sandbox_dir);
        fs::create_dir_all(&user_data_dir)
            .map_err(|e| format!("failed to create webview data dir: {e}"))?;

        let icon_ico = sandbox_dir.join(".fictil").join("icon.ico");
        if fs::symlink_metadata(&icon_ico).is_err() {
            let _ = fictil_host::ensure_app_icon(sandbox_dir, app_id, &manifest.name, None);
        }

        let title = if manifest.window.title.trim().is_empty() {
            &manifest.name
        } else {
            &manifest.window.title
        };
        let border = BorderStyle::new(settings.border_visible, settings.border_width_px);
        let args = build_web_runner_args(
            app_id,
            title,
            origin_url,
            &user_data_dir,
            self.gateway.pac_url(),
            manifest.window.width,
            manifest.window.height,
            &self.daemon_pipe,
            border,
            settings.download_dir.as_deref(),
            sandbox_dir,
        );

        let mut cmd = Command::new(&runner_exe);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn fictil-runner.exe: {e}"))?;
        let pid = child
            .id()
            .ok_or_else(|| "spawned fictil-runner.exe exited immediately".to_string())?;

        let stop_token = CancellationToken::new();
        let watch_stop = stop_token.clone();
        let supervisor = Arc::clone(self);
        let owned_app_id = app_id.to_string();

        let task = tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = watch_stop.cancelled() => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
                _ = child.wait() => {
                    supervisor.on_runner_exited(&owned_app_id, generation).await;
                }
            }
        });

        Ok((pid, stop_token, task))
    }

    fn spawn_overlay_runner(
        self: &Arc<Self>,
        app_id: &str,
        generation: u64,
        target_hwnd: usize,
        settings: &Settings,
    ) -> Result<(u32, CancellationToken, JoinHandle<()>), String> {
        let runner_exe = std::env::current_exe()
            .map_err(|e| format!("failed to locate fictild executable: {e}"))?
            .with_file_name("fictil-runner.exe");
        if !runner_exe.is_file() {
            return Err(format!(
                "fictil-runner.exe not found next to fictild ({})",
                runner_exe.display()
            ));
        }
        let border = BorderStyle::new(settings.border_visible, settings.border_width_px);
        let border_width = border.width_px.to_string();
        let border_visible = if border.visible { "true" } else { "false" };
        let target_hwnd_str = target_hwnd.to_string();

        let mut cmd = Command::new(&runner_exe);
        cmd.args([
            "--mode",
            "overlay",
            "--app-id",
            app_id,
            "--target-hwnd",
            &target_hwnd_str,
            "--pipe",
            &self.daemon_pipe,
            "--border-width",
            &border_width,
            "--border-visible",
            border_visible,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn overlay fictil-runner.exe: {e}"))?;
        let pid = child
            .id()
            .ok_or_else(|| "spawned overlay fictil-runner.exe exited immediately".to_string())?;

        let stop_token = CancellationToken::new();
        let watch_stop = stop_token.clone();
        let supervisor = Arc::clone(self);
        let owned_app_id = app_id.to_string();

        let task = tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = watch_stop.cancelled() => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
                _ = child.wait() => {
                    supervisor.on_overlay_exited(&owned_app_id, generation);
                }
            }
        });

        Ok((pid, stop_token, task))
    }

    fn on_overlay_exited(&self, app_id: &str, generation: u64) {
        let mut apps = self
            .apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = apps.get_mut(app_id) {
            if existing.generation == generation {
                existing.overlay_pid = None;
                existing.overlay_stop = None;
                existing.overlay_task = None;
            }
        }
    }

    async fn on_runner_exited(&self, app_id: &str, generation: u64) {
        let entry = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match apps.get(app_id) {
                Some(existing) if existing.generation == generation => apps.remove(app_id),
                _ => None,
            }
        };
        let Some(mut entry) = entry else {
            return;
        };
        // Detach our own JoinHandle so cleanup doesn't self-await.
        entry.runner_task.take();
        entry.runner_stop.take();
        self.gateway.remove_route(app_id);
        if let Some(driver) = self.driver() {
            cleanup_entry(driver.as_ref(), entry).await;
        }
    }

    fn spawn_backend_watcher(
        self: &Arc<Self>,
        app_id: String,
        generation: u64,
        driver: Arc<WinUserlandSandbox>,
        handle_id: SandboxHandleId,
        stop: CancellationToken,
    ) -> JoinHandle<()> {
        let supervisor = Arc::clone(self);
        let handle_id_for_check = handle_id.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(EXIT_WATCH_POLL_INTERVAL);
            loop {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => break,
                    _ = interval.tick() => {
                        match driver.list_pids(&handle_id).await {
                            Ok(pids) if !pids.is_empty() => continue,
                            Ok(_) | Err(SandboxError::NotFound(_)) => {
                                supervisor
                                    .on_backend_exited(
                                        &app_id,
                                        generation,
                                        &handle_id_for_check,
                                        driver.as_ref(),
                                    )
                                    .await;
                                break;
                            }
                            Err(_) => continue,
                        }
                    }
                }
            }
        })
    }

    async fn on_backend_exited(
        &self,
        app_id: &str,
        generation: u64,
        handle_id: &SandboxHandleId,
        driver: &WinUserlandSandbox,
    ) {
        let entry = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match apps.get(app_id) {
                Some(existing)
                    if existing.generation == generation
                        && existing.handle_id.as_ref() == Some(handle_id) =>
                {
                    apps.remove(app_id)
                }
                _ => None,
            }
        };
        let Some(mut entry) = entry else {
            return;
        };
        // Detach our own JoinHandle so cleanup doesn't self-await.
        entry.backend_watch_task.take();
        self.gateway.remove_route(app_id);
        cleanup_entry(driver, entry).await;
    }
}

async fn cleanup_entry(driver: &WinUserlandSandbox, mut entry: ManagedAppEntry) {
    entry.backend_watch_stop.cancel();
    if let Some(stop_runner) = entry.runner_stop.take() {
        stop_runner.cancel();
    }
    if let Some(stop_overlay) = entry.overlay_stop.take() {
        stop_overlay.cancel();
    }
    if let Some(handle_id) = entry.handle_id.take() {
        let _ = driver.terminate_tree(&handle_id).await;
    }
    if let Some(task) = entry.runner_task.take() {
        let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
    }
    if let Some(task) = entry.overlay_task.take() {
        let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
    }
    if let Some(task) = entry.backend_watch_task.take() {
        task.abort();
        let _ = task.await;
    }
}

async fn stop_entry_tasks_only(mut entry: ManagedAppEntry) {
    entry.backend_watch_stop.cancel();
    if let Some(stop_runner) = entry.runner_stop.take() {
        stop_runner.cancel();
    }
    if let Some(stop_overlay) = entry.overlay_stop.take() {
        stop_overlay.cancel();
    }
    if let Some(task) = entry.runner_task.take() {
        let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
    }
    if let Some(task) = entry.overlay_task.take() {
        let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, task).await;
    }
    if let Some(task) = entry.backend_watch_task.take() {
        task.abort();
        let _ = task.await;
    }
}

fn validate_static_dist_target_lexical(
    sandbox_dir: &Path,
    static_dist_rel: &str,
) -> Result<PathBuf, String> {
    let trimmed = static_dist_rel.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("build.staticDist must not be empty".into());
    }
    let rel_path = Path::new(trimmed);
    if rel_path.is_absolute() || trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(format!("build.staticDist must be relative to workspace: {trimmed:?}"));
    }
    let mut clean = PathBuf::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                let norm = s.trim_end_matches(['.', ' ']);
                if norm.is_empty()
                    || s.contains(':')
                    || norm.eq_ignore_ascii_case(".git")
                    || norm.eq_ignore_ascii_case(".fictil")
                {
                    return Err(format!("build.staticDist targets forbidden path segment: {trimmed:?}"));
                }
                clean.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("build.staticDist escapes workspace boundary: {trimmed:?}"));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("build.staticDist must point to a subdirectory inside workspace".into());
    }
    Ok(sandbox_dir.join("workspace").join(clean))
}

pub(crate) fn app_requires_backend(
    sandbox_dir: &Path,
    manifest: &FictilManifest,
    app_state: Option<AppState>,
) -> bool {
    if manifest.kind != AppKind::Web {
        return true;
    }
    if app_state == Some(AppState::Installed) {
        if let Some(static_dist) = manifest.build.as_ref().and_then(|b| b.static_dist_trimmed()) {
            if resolve_safe_static_dist(sandbox_dir, static_dist).is_ok() {
                return false;
            }
        }
    }
    true
}

pub(crate) fn resolve_safe_static_dist(
    sandbox_dir: &Path,
    static_dist_rel: &str,
) -> Result<PathBuf, String> {
    let candidate = validate_static_dist_target_lexical(sandbox_dir, static_dist_rel)?;
    let workspace_dir = sandbox_dir.join("workspace");
    let ws_meta = fs::symlink_metadata(&workspace_dir)
        .map_err(|_| "workspace directory not found".to_string())?;
    if is_reparse_or_symlink(&ws_meta) || !ws_meta.is_dir() {
        return Err("workspace directory must not be a symlink or reparse point".into());
    }
    let rel = candidate
        .strip_prefix(&workspace_dir)
        .map_err(|_| "build.staticDist escapes workspace boundary".to_string())?;
    let mut cur = workspace_dir.clone();
    for comp in rel.components() {
        cur.push(comp);
        let meta = fs::symlink_metadata(&cur)
            .map_err(|_| format!("staticDist path missing: {}", cur.display()))?;
        if is_reparse_or_symlink(&meta) {
            return Err("build.staticDist traverses symlink or reparse point".into());
        }
    }
    let dist_meta = fs::symlink_metadata(&candidate)
        .map_err(|_| "build.staticDist directory not found".to_string())?;
    if is_reparse_or_symlink(&dist_meta) || !dist_meta.is_dir() {
        return Err("build.staticDist must be a regular directory".into());
    }
    let canon_ws = fs::canonicalize(&workspace_dir)
        .map_err(|e| format!("cannot canonicalize workspace: {e}"))?;
    let canon_dist = fs::canonicalize(&candidate)
        .map_err(|e| format!("cannot canonicalize staticDist: {e}"))?;
    if !canon_dist.starts_with(&canon_ws) {
        return Err("build.staticDist canonical path escapes workspace".into());
    }
    let canon_rel = canon_dist
        .strip_prefix(&canon_ws)
        .map_err(|_| "build.staticDist canonical path escapes workspace".to_string())?;
    if canon_rel.as_os_str().is_empty() {
        return Err("build.staticDist must point to a subdirectory inside workspace".into());
    }
    for comp in canon_rel.components() {
        if let Component::Normal(seg) = comp {
            let s = seg.to_string_lossy();
            let norm = s.trim_end_matches(['.', ' ']);
            if norm.is_empty()
                || s.contains(':')
                || norm.eq_ignore_ascii_case(".git")
                || norm.eq_ignore_ascii_case(".fictil")
            {
                return Err(format!(
                    "build.staticDist targets forbidden path segment: {static_dist_rel:?}"
                ));
            }
        }
    }
    let index_html = candidate.join("index.html");
    if !is_safe_file_within(sandbox_dir, &index_html)
        || !is_safe_file_within(&workspace_dir, &index_html)
    {
        return Err("build.staticDist/index.html is missing or unsafe".into());
    }
    Ok(candidate)
}

fn validate_manifest_command_for_exec(
    root: &FictilRoot,
    sandbox_dir: &Path,
    policy: &ToolPolicyGate,
    cmd: &str,
    args: &[String],
    cwd_rel: &str,
) -> Result<PathBuf, String> {
    let cwd = policy
        .check_read_path(cwd_rel)
        .map_err(|e| format!("invalid command cwd {cwd_rel:?}: {e}"))?;
    let trusted_stem = resolve_trusted_runtime_stem(root, sandbox_dir, cmd);
    let classify_cmd = trusted_stem.as_deref().unwrap_or(cmd);
    match policy.classify_command(classify_cmd, args) {
        PolicyDecision::Allow => Ok(cwd),
        PolicyDecision::Deny { reason } => {
            Err(format!("manifest command denied by policy: {reason}"))
        }
        PolicyDecision::RequireApproval(req) => {
            if req.action_kind != "command_exec" {
                return Err(format!(
                    "manifest command requires approval ({}): {}",
                    req.action_kind, req.raw_command
                ));
            }
            let Some(stem) = trusted_stem.as_deref() else {
                return Err(format!(
                    "manifest command binary is not a trusted runtime: {}",
                    req.raw_command
                ));
            };
            let allowed = match stem {
                "node" | "python" | "python3" => first_non_flag_arg(args).is_some_and(|script| {
                    let rel = join_workspace_rel(cwd_rel, script);
                    policy
                        .check_read_path(&rel)
                        .is_ok_and(|abs| abs.is_file())
                }),
                "pnpm" | "npm" => {
                    let has_location_global = args.windows(2).any(|w| {
                        w[0].eq_ignore_ascii_case("--location")
                            && w[1].eq_ignore_ascii_case("global")
                    });
                    !has_location_global
                        && !args.iter().any(|a| is_unsafe_pkg_flag_for_exec(a))
                        && args.first().map(String::as_str) == Some("run")
                        && args
                            .get(1)
                            .is_some_and(|s| !s.is_empty() && !s.starts_with('-'))
                }
                _ => false,
            };
            if allowed {
                Ok(cwd)
            } else {
                Err(format!(
                    "manifest command requires approval: {}",
                    req.raw_command
                ))
            }
        }
    }
}

fn first_non_flag_arg(args: &[String]) -> Option<&str> {
    args.iter()
        .map(String::as_str)
        .find(|a| !a.is_empty() && !a.starts_with('-'))
}

fn join_workspace_rel(cwd_rel: &str, entry: &str) -> String {
    let cwd = cwd_rel.trim().replace('\\', "/");
    let cwd = cwd.trim_start_matches("./").trim_end_matches('/');
    let entry = entry.replace('\\', "/");
    if cwd.is_empty() || cwd == "." {
        entry
    } else {
        format!("{cwd}/{entry}")
    }
}

fn is_unsafe_pkg_flag_for_exec(arg: &str) -> bool {
    let lower = arg.to_ascii_lowercase();
    lower == "--script-shell"
        || lower.starts_with("--script-shell=")
        || lower == "--dir"
        || lower.starts_with("--dir=")
        || lower == "--prefix"
        || lower.starts_with("--prefix=")
        || lower == "--global"
        || lower.starts_with("--global=")
        || lower == "--call"
        || lower.starts_with("--call=")
        || lower == "--package"
        || lower.starts_with("--package=")
        || lower == "--yes"
        || lower.starts_with("--yes=")
        || lower.starts_with("--config.")
        || lower == "--location=global"
        || arg == "-y"
        || arg == "-C"
        || (arg.starts_with("-C") && arg.len() > 2)
        || arg == "-g"
        || arg == "-c"
        || (arg.starts_with("-c") && arg.len() > 2 && arg.as_bytes()[2] != b'-')
        || arg == "-p"
        || (arg.starts_with("-p") && arg.len() > 2 && arg.as_bytes()[2] != b'-')
}

pub(crate) fn inject_manifest_byok_base_url_aliases(
    extra_env: &mut HashMap<String, String>,
    sandbox_dir: &Path,
    base_url: &str,
) {
    let manifest_path = sandbox_dir.join("fictil.manifest.json");
    let Ok(manifest) = FictilManifest::load(&manifest_path) else {
        return;
    };
    for req in &manifest.required_secrets {
        if !req.supports_byok_proxy {
            continue;
        }
        if let Some(alias) = req.byok_base_url_env.as_deref().map(str::trim) {
            if fictil_core::manifest::is_valid_byok_base_url_env_key(alias) {
                insert_env_case_insensitive(extra_env, alias, base_url.to_string());
            }
        }
    }
}

fn format_command_output(stdout: &str, stderr: &str) -> String {
    match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => stdout.to_string(),
        (true, false) => stderr.to_string(),
        (false, false) => format!("{stdout}\n{stderr}"),
    }
}

fn build_byok_upstream_config(
    root: &FictilRoot,
    settings: &Settings,
) -> Result<ByokUpstreamConfig, String> {
    let resolved = settings.ai.resolve_active();
    let api_key = if resolved.protocol.is_local_cli() {
        String::new()
    } else {
        SecretStore::get_secret(&root.secrets_path(), &resolved.secret_key_name)
            .map_err(|e| format!("failed to read global AI secret: {e}"))?
            .unwrap_or_default()
    };

    let base_url = resolved
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_byok_base_url(resolved.protocol))
        .to_string();

    Ok(ByokUpstreamConfig {
        provider: resolved.protocol,
        base_url,
        api_key,
        default_model: (!resolved.model_id.trim().is_empty()).then_some(resolved.model_id),
    })
}

fn default_byok_base_url(provider: AiProviderKind) -> &'static str {
    match provider {
        AiProviderKind::OpenAiCompatible => DEFAULT_OPENAI_BASE_URL,
        AiProviderKind::Anthropic => DEFAULT_ANTHROPIC_BASE_URL,
        AiProviderKind::Gemini => DEFAULT_GEMINI_BASE_URL,
        AiProviderKind::ClaudeCli | AiProviderKind::CodexCli | AiProviderKind::GeminiCli => "",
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

struct InFlightCancelGuard<'a> {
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

#[allow(clippy::too_many_arguments)]
fn build_web_runner_args(
    app_id: &str,
    title: &str,
    origin_url: &str,
    user_data_dir: &Path,
    pac_url: &str,
    width: u32,
    height: u32,
    daemon_pipe: &str,
    border: BorderStyle,
    download_dir: Option<&str>,
    sandbox_dir: &Path,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec![
        "--mode".into(),
        "web".into(),
        "--app-id".into(),
        app_id.into(),
        "--title".into(),
        title.into(),
        "--url".into(),
        origin_url.into(),
        "--user-data-dir".into(),
        user_data_dir.as_os_str().to_os_string(),
        "--pac-url".into(),
        pac_url.into(),
        "--width".into(),
        width.max(320).to_string().into(),
        "--height".into(),
        height.max(240).to_string().into(),
        "--pipe".into(),
        daemon_pipe.into(),
        "--border-width".into(),
        border.width_px.to_string().into(),
        "--border-visible".into(),
        if border.visible { "true" } else { "false" }.into(),
    ];
    if let Some(dir) = download_dir.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--download-dir".into());
        args.push(dir.into());
    }
    let icon_path = sandbox_dir.join(".fictil").join("icon.ico");
    if is_safe_file_within(sandbox_dir, &icon_path) {
        args.push("--icon".into());
        args.push(icon_path.into_os_string());
    }
    args
}

pub fn load_and_normalize_manifest(sandbox_dir: &Path, app_id: &str) -> Result<FictilManifest, String> {
    let sandbox_manifest = sandbox_dir.join("fictil.manifest.json");
    if !is_safe_file_within(sandbox_dir, &sandbox_manifest) {
        return Err(format!("no safe fictil.manifest.json found for app '{app_id}'"));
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

fn insert_env_case_insensitive(target: &mut HashMap<String, String>, key: &str, value: String) {
    if let Some(old_key) = target
        .keys()
        .find(|existing| existing.eq_ignore_ascii_case(key))
        .cloned()
    {
        target.remove(&old_key);
    }
    target.insert(key.to_string(), value);
}

fn merge_command_env(
    cmd_env: &BTreeMap<String, String>,
    overrides: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut env = HashMap::new();
    for (k, v) in cmd_env {
        if is_protected_manifest_env_key(k) {
            continue;
        }
        if overrides.keys().any(|ok| ok.eq_ignore_ascii_case(k)) {
            continue;
        }
        env.insert(k.clone(), v.clone());
    }
    env
}

fn manifest_uses_port_placeholder(manifest: &FictilManifest) -> bool {
    if manifest.start.args.iter().any(|a| a.contains("{{PORT}}")) {
        return true;
    }
    if manifest.start.env.values().any(|v| v.contains("{{PORT}}")) {
        return true;
    }
    matches!(&manifest.readiness, ReadinessSpec::Http { url, .. } if url.contains("{{PORT}}"))
}

fn resolve_readiness_url(template: &str, allocated_port: Option<u16>) -> Result<String, String> {
    if template.contains("{{PORT}}") {
        let Some(port) = allocated_port else {
            return Err(format!(
                "readiness URL {template:?} references {{{{PORT}}}} but no loopback port was allocated"
            ));
        };
        Ok(template.replace("{{PORT}}", &port.to_string()))
    } else {
        Ok(template.to_string())
    }
}

async fn wait_for_http_ready_with_exit_check(
    driver: &dyn SandboxDriver,
    handle_id: &SandboxHandleId,
    url: &str,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let probe = PortBroker::wait_http_ready(url, timeout);
    let exit_watcher = async {
        loop {
            match driver.list_pids(handle_id).await {
                Ok(pids) if pids.is_empty() => return,
                Err(SandboxError::NotFound(_)) => return,
                _ => {}
            }
            tokio::time::sleep(READINESS_EXIT_POLL_INTERVAL).await;
        }
    };

    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err("launch cancelled".into()),
        _ = exit_watcher => Err(format!(
            "sandbox process exited before HTTP endpoint became ready at {url}"
        )),
        res = probe => res.map_err(|e| format!("HTTP readiness failed: {e}")),
    }
}

/// Defense-in-depth pattern scrubber replacing any `fictil-tok-[A-Za-z0-9_-]+`
/// ephemeral BYOK token even after revocation or daemon restart.
pub(crate) fn redact_byok_token_patterns(input: &str) -> String {
    const PREFIX: &str = "fictil-tok-";
    if !input.contains(PREFIX) {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(PREFIX) {
        out.push_str(&rest[..idx]);
        let after_prefix = &rest[idx + PREFIX.len()..];
        let token_tail_len = after_prefix
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
            .count();
        if token_tail_len > 0 {
            out.push_str(REDACTED_PLACEHOLDER);
            rest = &after_prefix[token_tail_len..];
        } else {
            out.push_str(PREFIX);
            rest = after_prefix;
        }
    }
    out.push_str(rest);
    out
}

fn read_log_lines_redacted(
    sandbox_dir: &Path,
    path: &Path,
    redactor: &SecretRedactor,
    max_lines: usize,
) -> Vec<String> {
    if !is_safe_file_within(sandbox_dir, path) {
        return Vec::new();
    }
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    let file_len = meta.len();
    let skip_partial_first = file_len > MAX_LOG_READ_BYTES;
    if skip_partial_first {
        let offset = file_len - MAX_LOG_READ_BYTES;
        if file.seek(SeekFrom::Start(offset)).is_err() {
            return Vec::new();
        }
    }
    let mut buf = Vec::new();
    if file.take(MAX_LOG_READ_BYTES).read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let slice = if skip_partial_first {
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            &buf[pos + 1..]
        } else {
            return vec![OVERSIZED_LOG_LINE_PLACEHOLDER.to_string()];
        }
    } else {
        &buf[..]
    };
    let raw = String::from_utf8_lossy(slice);
    // Redact before stripping ANSI or truncating lines so secrets spanning escape sequences or bounds never leak.
    let redacted = redact_byok_token_patterns(&redactor.redact(&raw));
    let cleaned = strip_ansi_escapes(&redacted);
    let lines: Vec<String> = cleaned.lines().map(str::to_string).collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].to_vec()
}

#[cfg(windows)]
fn focus_visible_window_for_pids(pids: &[u32]) -> bool {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        SetForegroundWindow, ShowWindowAsync, SW_RESTORE,
    };

    if pids.is_empty() {
        return false;
    }

    struct SearchState<'a> {
        pids: &'a [u32],
        found: Option<HWND>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to the live stack-allocated `SearchState` passed into `EnumWindows`.
        let state = &mut *(lparam.0 as *mut SearchState<'_>);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut window_pid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut window_pid));
        if window_pid == 0 || !state.pids.contains(&window_pid) {
            return BOOL(1);
        }
        let mut class_buf = [0u16; 64];
        let class_len = GetClassNameW(hwnd, &mut class_buf);
        if class_len > 0 {
            let class_name = String::from_utf16_lossy(&class_buf[..class_len as usize]);
            if class_name.eq_ignore_ascii_case("ConsoleWindowClass") {
                return BOOL(1);
            }
        }
        state.found = Some(hwnd);
        BOOL(0)
    }

    let mut state = SearchState { pids, found: None };
    // SAFETY: `state` outlives `EnumWindows`, which invokes `enum_proc` synchronously on this thread.
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM((&mut state as *mut SearchState<'_>) as isize));
        if let Some(hwnd) = state.found {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
            return true;
        }
    }
    false
}

#[cfg(not(windows))]
fn focus_visible_window_for_pids(_pids: &[u32]) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_web_runner_args_passes_icon_only_when_safe_file_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let sb = tmp.path().join("sandbox");
        let fictil_dir = sb.join(".fictil");
        let udata = webview2_user_data_dir(&sb);
        fs::create_dir_all(&fictil_dir).unwrap();

        let args_without_icon = build_web_runner_args(
            "demo",
            "Demo",
            "http://demo.fictil.local",
            &udata,
            "http://127.0.0.1:9999/proxy.pac",
            1000,
            700,
            r"\\.\pipe\fictild-test",
            BorderStyle::new(true, 2),
            None,
            &sb,
        );
        assert!(
            !args_without_icon.iter().any(|a| a == "--icon"),
            "missing icon.ico must not emit --icon"
        );
        assert!(
            !args_without_icon.iter().any(|a| a == "--download-dir"),
            "None download_dir must not emit --download-dir"
        );

        let icon_path = fictil_dir.join("icon.ico");
        fs::write(&icon_path, b"ico-bytes").unwrap();
        let args_with_icon = build_web_runner_args(
            "demo",
            "Demo",
            "http://demo.fictil.local",
            &udata,
            "http://127.0.0.1:9999/proxy.pac",
            1000,
            700,
            r"\\.\pipe\fictild-test",
            BorderStyle::new(true, 2),
            Some(r"D:\Downloads\Fictil"),
            &sb,
        );
        let icon_idx = args_with_icon
            .iter()
            .position(|a| a == "--icon")
            .expect("safe icon.ico must emit --icon");
        assert_eq!(args_with_icon[icon_idx + 1], icon_path.as_os_str());
        let dl_idx = args_with_icon
            .iter()
            .position(|a| a == "--download-dir")
            .expect("configured download_dir must emit --download-dir");
        assert_eq!(args_with_icon[dl_idx + 1], r"D:\Downloads\Fictil");
    }

    #[tokio::test]
    async fn launch_app_focuses_already_running_static_dist_web_runner() {
        use async_trait::async_trait;
        use fictil_ipc::{IpcServer, RpcError, RpcHandler};
        use serde_json::Value;

        struct FocusHandler {
            calls: Arc<StdMutex<Vec<String>>>,
        }

        #[async_trait]
        impl RpcHandler for FocusHandler {
            async fn handle(&self, method: &str, _params: Value) -> Result<Value, RpcError> {
                self.calls.lock().unwrap().push(method.to_string());
                Ok(serde_json::json!({ "ok": true }))
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let app_id = "focus-static";
        let sandbox_dir = root.try_sandbox_dir(app_id).unwrap();
        fs::create_dir_all(sandbox_dir.join("workspace")).unwrap();
        let manifest = FictilManifest::sample_web(app_id, "Focus Static");
        manifest.save(&sandbox_dir.join("fictil.manifest.json")).unwrap();

        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let settings = Settings::default();
        let driver = Arc::new(WinUserlandSandbox::new(root.clone(), settings.clone()));
        let supervisor = Arc::new(ManagedAppSupervisor::new(
            Some(driver),
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-focus-static".into(),
            CancellationToken::new(),
        ));

        let control_pipe = format!(r"\\.\pipe\fictil-runner-static-{}", uuid::Uuid::new_v4());
        let server = IpcServer::bind(&control_pipe).unwrap();
        let calls = Arc::new(StdMutex::new(Vec::new()));
        let handler = Arc::new(FocusHandler {
            calls: Arc::clone(&calls),
        });
        let shutdown = CancellationToken::new();
        let srv_shutdown = shutdown.clone();
        let srv_task = tokio::spawn(async move {
            let _ = server.serve(handler, srv_shutdown).await;
        });

        let window_hub = WindowHub::new();
        window_hub.register_control(app_id, 5555, 0, control_pipe, fictil_window::WindowMode::Web);
        supervisor.apps.lock().unwrap().insert(
            app_id.to_string(),
            ManagedAppEntry {
                app_id: app_id.to_string(),
                kind: AppKind::Web,
                serve_mode: ServeMode::StaticDist,
                handle_id: None,
                root_pid: 0,
                origin: Some(GatewayServer::app_origin(app_id)),
                runner_pid: Some(5555),
                runner_stop: None,
                runner_task: None,
                overlay_pid: None,
                overlay_stop: None,
                overlay_task: None,
                generation: 1,
                backend_watch_stop: CancellationToken::new(),
                backend_watch_task: None,
            },
        );

        let outcome = supervisor
            .launch_app(
                &root,
                &settings,
                app_id,
                Some(AppState::Installed),
                true,
                false,
                &window_hub,
            )
            .await
            .unwrap();
        assert_eq!(outcome.serve_mode, ServeMode::StaticDist);
        assert_eq!(outcome.runner_pid, Some(5555));
        assert_eq!(*calls.lock().unwrap(), vec!["focus_window".to_string()]);

        shutdown.cancel();
        let _ = srv_task.await;
        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }

    #[tokio::test]
    async fn launch_app_focuses_already_running_dev_server_web_runner() {
        use async_trait::async_trait;
        use fictil_ipc::{IpcServer, RpcError, RpcHandler};
        use serde_json::Value;

        struct FocusHandler {
            calls: Arc<StdMutex<Vec<String>>>,
        }

        #[async_trait]
        impl RpcHandler for FocusHandler {
            async fn handle(&self, method: &str, _params: Value) -> Result<Value, RpcError> {
                self.calls.lock().unwrap().push(method.to_string());
                Ok(serde_json::json!({ "ok": true }))
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let app_id = "focus-dev";
        let sandbox_dir = root.try_sandbox_dir(app_id).unwrap();
        let workspace = sandbox_dir.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("keep.js"), "setTimeout(() => {}, 10000);\n").unwrap();
        let mut manifest = FictilManifest::sample_web(app_id, "Focus Dev");
        manifest.start.cmd = "node".into();
        manifest.start.args = vec!["keep.js".into()];
        manifest.save(&sandbox_dir.join("fictil.manifest.json")).unwrap();

        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let settings = Settings::default();
        let driver = Arc::new(WinUserlandSandbox::new(root.clone(), settings.clone()));
        let supervisor = Arc::new(ManagedAppSupervisor::new(
            Some(Arc::clone(&driver)),
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-focus-dev".into(),
            CancellationToken::new(),
        ));

        let sandbox_ctx = SandboxContext {
            app_id: app_id.to_string(),
            sandbox_dir: sandbox_dir.clone(),
            manifest: manifest.clone(),
            settings: settings.clone(),
            extra_env: HashMap::new(),
        };
        let handle = driver
            .launch_app(
                &sandbox_ctx,
                &LaunchSpec {
                    program: PathBuf::from("node"),
                    args: vec!["keep.js".into()],
                    cwd: workspace,
                    env: HashMap::new(),
                    hide_window: true,
                    allocate_port: true,
                    log_file: None,
                },
            )
            .await
            .unwrap();

        let control_pipe = format!(r"\\.\pipe\fictil-runner-dev-{}", uuid::Uuid::new_v4());
        let server = IpcServer::bind(&control_pipe).unwrap();
        let calls = Arc::new(StdMutex::new(Vec::new()));
        let handler = Arc::new(FocusHandler {
            calls: Arc::clone(&calls),
        });
        let shutdown = CancellationToken::new();
        let srv_shutdown = shutdown.clone();
        let srv_task = tokio::spawn(async move {
            let _ = server.serve(handler, srv_shutdown).await;
        });

        let window_hub = WindowHub::new();
        window_hub.register_control(app_id, 6666, 0, control_pipe, fictil_window::WindowMode::Web);
        supervisor.apps.lock().unwrap().insert(
            app_id.to_string(),
            ManagedAppEntry {
                app_id: app_id.to_string(),
                kind: AppKind::Web,
                serve_mode: ServeMode::DevServer,
                handle_id: Some(handle.id.clone()),
                root_pid: handle.root_pid,
                origin: Some(GatewayServer::app_origin(app_id)),
                runner_pid: Some(6666),
                runner_stop: None,
                runner_task: None,
                overlay_pid: None,
                overlay_stop: None,
                overlay_task: None,
                generation: 1,
                backend_watch_stop: CancellationToken::new(),
                backend_watch_task: None,
            },
        );

        let outcome = supervisor
            .launch_app(
                &root,
                &settings,
                app_id,
                Some(AppState::Draft),
                true,
                false,
                &window_hub,
            )
            .await
            .unwrap();
        assert_eq!(outcome.serve_mode, ServeMode::DevServer);
        assert_eq!(outcome.runner_pid, Some(6666));
        assert_eq!(*calls.lock().unwrap(), vec!["focus_window".to_string()]);

        let _ = driver.terminate_tree(&handle.id).await;
        shutdown.cancel();
        let _ = srv_task.await;
        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }

    #[test]
    fn focus_visible_window_for_empty_pids_returns_false() {
        assert!(!focus_visible_window_for_pids(&[]));
    }

    #[test]
    fn redact_byok_token_patterns_scrubs_ephemeral_tokens() {
        let input = "auth=Bearer fictil-tok-abcdef0123456789 next=fictil-tok-a_b-c literal=fictil-tok-";
        assert_eq!(
            redact_byok_token_patterns(input),
            "auth=Bearer [REDACTED_SECRET] next=[REDACTED_SECRET] literal=fictil-tok-"
        );
        assert_eq!(redact_byok_token_patterns("clean log line"), "clean log line");
    }

    #[test]
    fn is_safe_file_within_accepts_regular_sandbox_file_and_rejects_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let sb = tmp.path().join("sandbox");
        let outside = tmp.path().join("outside.txt");
        fs::create_dir_all(sb.join(".fictil").join("logs")).unwrap();
        fs::write(&outside, "secret").unwrap();
        let log = sb.join(".fictil").join("logs").join("app.log");
        fs::write(&log, "ok").unwrap();

        assert!(is_safe_file_within(&sb, &log));
        assert!(!is_safe_file_within(&sb, &outside));
        assert!(!is_safe_file_within(&sb, &sb.join("..").join("outside.txt")));
        assert!(!is_safe_file_within(&sb, &sb.join("missing.log")));
    }

    #[test]
    fn webview2_user_data_dir_matches_sandbox_webview2_bucket() {
        let sb = Path::new(r"D:\Fictil\sandboxes\abc12345");
        assert_eq!(webview2_user_data_dir(sb), sb.join("webview2"));
    }

    #[test]
    fn read_log_lines_redacted_omits_oversized_single_line_secret() {
        let tmp = tempfile::tempdir().unwrap();
        let sb = tmp.path().join("sandbox");
        let log_dir = sb.join(".fictil").join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        let log_path = log_dir.join("app.log");
        let secret = "sk-app-oversized-single-line-secret-888888";
        let mut content = vec![b'B'; (MAX_LOG_READ_BYTES as usize) + 64];
        content.extend_from_slice(secret.as_bytes());
        fs::write(&log_path, content).unwrap();

        let redactor = SecretRedactor::new([secret.to_string()]);
        let lines = read_log_lines_redacted(&sb, &log_path, &redactor, 50);
        assert_eq!(lines, vec![OVERSIZED_LOG_LINE_PLACEHOLDER.to_string()]);
        assert!(!lines[0].contains(secret));
        assert!(!lines[0].contains("888888"));
    }

    #[test]
    fn read_log_lines_redacted_strips_ansi_after_redaction() {
        let tmp = tempfile::tempdir().unwrap();
        let sb = tmp.path().join("sandbox");
        let log_dir = sb.join(".fictil").join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        let log_path = log_dir.join("app.log");
        let secret = "sk-ansi-secret-value-42";
        let raw = format!(
            "\x1b[32m\x1b[1mVITE\x1b[22m v5.4.21\x1b[39m ready\n\x1b[33mkey={secret}\x1b[39m\n"
        );
        fs::write(&log_path, raw).unwrap();

        let redactor = SecretRedactor::new([secret.to_string()]);
        let lines = read_log_lines_redacted(&sb, &log_path, &redactor, 50);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "VITE v5.4.21 ready");
        assert!(!lines[1].contains('\x1b'));
        assert!(!lines[1].contains(secret));
        assert!(lines[1].contains(REDACTED_PLACEHOLDER));
    }

    #[tokio::test]
    async fn run_static_build_maps_timeout_to_inner_err_for_fallback_to_dev() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let app_id = "timeout-build";
        let sandbox_dir = root.try_sandbox_dir(app_id).unwrap();
        let workspace = sandbox_dir.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("build.js"), "setTimeout(() => {}, 5000);\n").unwrap();

        let mut manifest = FictilManifest::sample_web(app_id, "Timeout Build");
        manifest.build = Some(fictil_core::BuildSpec::static_web(
            "node",
            vec!["build.js".into()],
            "dist",
        ));

        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let settings = Settings::default();
        let driver = Arc::new(WinUserlandSandbox::new(root.clone(), settings.clone()));
        let supervisor = ManagedAppSupervisor::new(
            Some(driver),
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-build-timeout".into(),
            CancellationToken::new(),
        );

        let outer = supervisor
            .run_static_build_with_timeout(&root, &settings, app_id, &manifest, Duration::from_millis(150))
            .await
            .expect("timeout must return Ok(Err(..)) so caller can fall back to dev_server");
        let err = outer.expect_err("timed-out build must fail inner result");
        assert!(err.to_ascii_lowercase().contains("timeout") || err.to_ascii_lowercase().contains("timed out"), "err: {err}");

        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }

    #[test]
    fn validate_static_dist_rejects_windows_trailing_dots_and_spaces_for_protected_dirs() {
        let sb = Path::new(r"D:\Fictil\sandboxes\demo");
        for bad in [".git.", ".fictil ", "sub/.git.", "sub/.fictil. ", "...", "   ."] {
            let err = validate_static_dist_target_lexical(sb, bad)
                .expect_err(&format!("should reject {bad:?}"));
            assert!(
                err.contains("forbidden") || err.contains("empty") || err.contains("subdirectory"),
                "unexpected error for {bad:?}: {err}"
            );
        }
        assert!(validate_static_dist_target_lexical(sb, "dist").is_ok());
        assert!(validate_static_dist_target_lexical(sb, "apps/web/dist").is_ok());
    }

    #[tokio::test]
    async fn rebuild_and_switch_to_static_checks_deleting_and_returns_not_applicable_when_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let app_id = "stopped-build";
        let sandbox_dir = root.try_sandbox_dir(app_id).unwrap();
        let workspace = sandbox_dir.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(
            workspace.join("build.js"),
            "const fs = require('fs'); fs.mkdirSync('dist', { recursive: true }); fs.writeFileSync('dist/index.html', '<h1>ok</h1>');\n",
        )
        .unwrap();

        let mut manifest = FictilManifest::sample_web(app_id, "Stopped Build");
        manifest.build = Some(fictil_core::BuildSpec::static_web(
            "node",
            vec!["build.js".into()],
            "dist",
        ));
        fs::write(
            sandbox_dir.join("fictil.manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let settings = Settings::default();
        let driver = Arc::new(WinUserlandSandbox::new(root.clone(), settings.clone()));
        let supervisor = Arc::new(ManagedAppSupervisor::new(
            Some(driver),
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-rebuild-stopped".into(),
            CancellationToken::new(),
        ));

        let del_guard = supervisor.begin_delete(app_id);
        let del_err = supervisor
            .rebuild_and_switch_to_static(&root, &settings, app_id)
            .await
            .expect_err("rebuild must reject while deleting");
        assert!(del_err.contains("being deleted"), "err: {del_err}");
        drop(del_guard);

        let outcome = supervisor
            .rebuild_and_switch_to_static(&root, &settings, app_id)
            .await
            .expect("rebuild without active entry should succeed with NotApplicable");
        assert!(
            matches!(outcome, RebuildOutcome::NotApplicable),
            "expected NotApplicable when app is not active in supervisor, got {outcome:?}"
        );

        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }

    #[test]
    fn inject_manifest_byok_base_url_aliases_sets_valid_byok_alias_only() {
        let tmp = tempfile::tempdir().unwrap();
        let sandbox_dir = tmp.path().join("nextchat-sb");
        fs::create_dir_all(&sandbox_dir).unwrap();

        let mut manifest = FictilManifest::sample_web("nextchat", "NextChat");
        manifest.required_secrets = vec![
            fictil_core::SecretRequirement {
                env: "OPENAI_API_KEY".into(),
                label: "OpenAI API Key".into(),
                optional: false,
                supports_byok_proxy: true,
                byok_base_url_env: Some("BASE_URL".into()),
            },
            fictil_core::SecretRequirement {
                env: "CUSTOM_KEY".into(),
                label: "Custom Key".into(),
                optional: true,
                supports_byok_proxy: false,
                byok_base_url_env: Some("IGNORED_URL".into()),
            },
        ];
        manifest.save(&sandbox_dir.join("fictil.manifest.json")).unwrap();

        let mut extra_env = HashMap::new();
        inject_manifest_byok_base_url_aliases(
            &mut extra_env,
            &sandbox_dir,
            "http://127.0.0.1:41234/byok/tok/v1",
        );
        assert_eq!(
            extra_env.get("BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:41234/byok/tok/v1")
        );
        assert!(!extra_env.contains_key("IGNORED_URL"));
    }
}
