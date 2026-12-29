use async_trait::async_trait;
use kiln_core::{KilnCoreError, KilnRoot, RegistryDb, SecretStore, Settings};
use kiln_gateway::{GatewayServer, UpstreamTarget};
use kiln_ipc::{DaemonStatus, IpcError, IpcServer, RpcError, RpcHandler};
use kiln_sandbox::{RuntimeCatalog, RuntimeManager};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

const DEFAULT_IDLE_EXIT_SECS: u64 = 10;
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(250);
const SHUTDOWN_FLUSH_DELAY: Duration = Duration::from_millis(25);
const MAX_SHIM_SEARCH_DEPTH: usize = 6;

pub struct DaemonConfig {
    pub pipe_name: String,
    pub explicit_kiln_root: Option<PathBuf>,
    pub bootstrap_path: Option<PathBuf>,
    pub idle_secs_override: Option<u64>,
}

struct KilnContext {
    root: KilnRoot,
    registry: RegistryDb,
    settings: Settings,
    runtime_manager: RuntimeManager,
}

impl KilnContext {
    fn open(root: KilnRoot) -> Result<Self, String> {
        root.ensure_layout()
            .map_err(|e| format!("failed to initialize KilnRoot layout: {e}"))?;
        let registry = RegistryDb::open(&root.registry_path())
            .map_err(|e| format!("failed to open registry.db: {e}"))?;
        let settings_path = settings_file_path(&root);
        let settings = Settings::load_or_default(&settings_path)
            .map_err(|e| format!("failed to load settings.json: {e}"))?;
        copy_sitecustomize_if_present(&root)?;
        let runtime_manager = RuntimeManager::new(root.clone(), RuntimeCatalog::default_windows_x64());

        Ok(Self {
            root,
            registry,
            settings,
            runtime_manager,
        })
    }
}

struct DaemonState {
    context: Option<KilnContext>,
    explicit_root: bool,
    bootstrap_path: Option<PathBuf>,
    idle_secs_override: Option<u64>,
    active_clients: HashMap<String, Option<u32>>,
    running_apps: HashMap<String, HashSet<u32>>,
    last_activity: Instant,
}

impl DaemonState {
    fn effective_idle_secs(&self) -> u64 {
        self.idle_secs_override
            .or_else(|| self.context.as_ref().map(|ctx| ctx.settings.idle_exit_secs))
            .unwrap_or(DEFAULT_IDLE_EXIT_SECS)
    }

    fn tray_keep_alive(&self) -> bool {
        self.context
            .as_ref()
            .is_some_and(|ctx| ctx.settings.tray_keep_alive)
    }

    fn is_idle(&self) -> bool {
        self.active_clients.is_empty() && self.running_apps.is_empty() && !self.tray_keep_alive()
    }

    fn touch_activity(&mut self) {
        self.last_activity = Instant::now();
    }

    fn prune_dead_pids(&mut self) -> bool {
        let mut pruned = false;
        self.active_clients.retain(|_, maybe_pid| match maybe_pid {
            Some(pid) if !kiln_sandbox::is_pid_alive(*pid) => {
                pruned = true;
                false
            }
            _ => true,
        });
        self.running_apps.retain(|_, pids| {
            let before = pids.len();
            pids.retain(|pid| kiln_sandbox::is_pid_alive(*pid));
            if pids.len() < before {
                pruned = true;
            }
            !pids.is_empty()
        });
        if pruned {
            self.touch_activity();
        }
        pruned
    }

    fn snapshot_status(&self, gateway_port: u16, pac_url: &str) -> DaemonStatus {
        let mut running_apps: Vec<String> = self.running_apps.keys().cloned().collect();
        running_apps.sort();
        DaemonStatus {
            pid: std::process::id(),
            gateway_port,
            pac_url: pac_url.to_string(),
            kiln_root: self
                .context
                .as_ref()
                .map(|ctx| ctx.root.root().to_string_lossy().into_owned()),
            active_clients: self.active_clients.len(),
            running_apps,
        }
    }
}

struct DaemonHandler {
    gateway_port: u16,
    pac_url: String,
    gateway: StdMutex<Option<GatewayServer>>,
    shutdown: CancellationToken,
    state: Mutex<DaemonState>,
}

impl DaemonHandler {
    fn status_value(&self, state: &DaemonState) -> Result<Value, RpcError> {
        serde_json::to_value(state.snapshot_status(self.gateway_port, &self.pac_url))
            .map_err(|e| RpcError::internal(format!("failed to serialize status: {e}")))
    }

    fn set_route(&self, app_id: &str, target: UpstreamTarget) -> Result<(), RpcError> {
        let guard = self
            .gateway
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(gateway) = guard.as_ref() else {
            return Err(RpcError::internal("gateway is shutting down"));
        };
        gateway.set_route(app_id, target);
        Ok(())
    }

    fn take_gateway(&self) -> Option<GatewayServer> {
        self.gateway
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    fn handle_locked(&self, state: &mut DaemonState, method: &str, params: Value) -> Result<Value, RpcError> {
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
            "update_settings" => {
                let patch = params.as_object().ok_or_else(|| {
                    RpcError::invalid_params("update_settings params must be a JSON object")
                })?;
                let ctx = require_context_mut(state)?;
                let mut merged = serde_json::to_value(&ctx.settings)
                    .map_err(|e| RpcError::internal(format!("failed to serialize settings: {e}")))?;
                merge_json_object(&mut merged, patch);
                let next: Settings = serde_json::from_value(merged)
                    .map_err(|e| RpcError::invalid_params(format!("invalid settings payload: {e}")))?;
                let settings_path = settings_file_path(&ctx.root);
                next.save(&settings_path)
                    .map_err(|e| RpcError::internal(format!("failed to save settings.json: {e}")))?;
                ctx.settings = next.clone();
                state.touch_activity();
                serde_json::to_value(next)
                    .map_err(|e| RpcError::internal(format!("failed to serialize settings: {e}")))
            }
            "set_kiln_root" => {
                let root_str = required_non_empty_str(&params, "root")?;
                let kiln_root = KilnRoot::new(PathBuf::from(root_str))
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                let ctx = KilnContext::open(kiln_root).map_err(RpcError::internal)?;
                if !state.explicit_root {
                    if let Some(bootstrap_path) = &state.bootstrap_path {
                        KilnRoot::save_bootstrap(bootstrap_path, ctx.root.root()).map_err(|e| {
                            RpcError::internal(format!("failed to persist bootstrap.json: {e}"))
                        })?;
                    }
                }
                state.context = Some(ctx);
                state.touch_activity();
                self.status_value(state)
            }
            "set_secret" => {
                let key = required_non_empty_str(&params, "key")?;
                let value = required_str(&params, "value")?;
                let ctx = require_context(state)?;
                SecretStore::set_secret(&ctx.root.secrets_path(), key, value).map_err(|e| match e {
                    KilnCoreError::InvalidSecretKey(msg) => RpcError::invalid_params(msg),
                    other => RpcError::internal(format!("failed to save secret: {other}")),
                })?;
                Ok(json!({ "ok": true, "key": key }))
            }
            "list_secret_keys" => {
                let ctx = require_context(state)?;
                let keys = SecretStore::list_keys(&ctx.root.secrets_path())
                    .map_err(|e| RpcError::internal(format!("failed to list secrets: {e}")))?;
                Ok(json!({ "keys": keys }))
            }
            "runtime_status" => {
                let ctx = require_context(state)?;
                let runtimes = ctx.runtime_manager.status_all();
                Ok(json!({ "runtimes": runtimes }))
            }
            "list_apps" => {
                let ctx = require_context(state)?;
                let apps = ctx
                    .registry
                    .list_apps()
                    .map_err(|e| RpcError::internal(format!("failed to list apps: {e}")))?;
                Ok(json!({ "apps": apps }))
            }
            "register_route" => {
                let raw_app_id = required_non_empty_str(&params, "app_id")?;
                let app_id = validate_and_normalize_app_id(raw_app_id)?;
                let target = parse_route_target(&params)?;
                self.set_route(&app_id, target)?;
                Ok(json!({
                    "app_id": app_id,
                    "origin": GatewayServer::app_origin(&app_id),
                    "pac_url": self.pac_url,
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

#[async_trait]
impl RpcHandler for DaemonHandler {
    async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let mut state = self.state.lock().await;
        self.handle_locked(&mut state, method, params)
    }
}

pub async fn run(config: DaemonConfig) -> Result<(), String> {
    // Bind the single-instance Named Pipe FIRST—before touching KilnRoot,
    // registry.db, shims, or the HTTP gateway—so a losing concurrent daemon
    // spawn exits immediately with zero filesystem, SQLite, or port side effects.
    let ipc_server = IpcServer::bind(&config.pipe_name).map_err(|e| match e {
        IpcError::Io(io_err) => format!("failed to bind IPC pipe {}: {io_err}", config.pipe_name),
        other => format!("failed to bind IPC pipe {}: {other}", config.pipe_name),
    })?;

    let explicit_root = config.explicit_kiln_root.is_some();
    let initial_context = resolve_initial_context(
        config.explicit_kiln_root.as_deref(),
        config.bootstrap_path.as_deref(),
    )?;

    let gateway = GatewayServer::start()
        .await
        .map_err(|e| format!("failed to start kiln-gateway: {e}"))?;
    let gateway_port = gateway.port();
    let pac_url = gateway.pac_url();
    let shutdown = CancellationToken::new();

    let handler = Arc::new(DaemonHandler {
        gateway_port,
        pac_url,
        gateway: StdMutex::new(Some(gateway)),
        shutdown: shutdown.clone(),
        state: Mutex::new(DaemonState {
            context: initial_context,
            explicit_root,
            bootstrap_path: config.bootstrap_path,
            idle_secs_override: config.idle_secs_override,
            active_clients: HashMap::new(),
            running_apps: HashMap::new(),
            last_activity: Instant::now(),
        }),
    });

    let watchdog_handler = Arc::clone(&handler);
    let watchdog_shutdown = shutdown.clone();
    let watchdog = tokio::spawn(async move {
        let mut interval = tokio::time::interval(IDLE_POLL_INTERVAL);
        loop {
            tokio::select! {
                biased;
                _ = watchdog_shutdown.cancelled() => break,
                _ = interval.tick() => {
                    let mut state = watchdog_handler.state.lock().await;
                    state.prune_dead_pids();
                    if !state.is_idle() {
                        state.touch_activity();
                        continue;
                    }
                    let idle_limit = Duration::from_secs(state.effective_idle_secs());
                    if state.last_activity.elapsed() >= idle_limit {
                        watchdog_shutdown.cancel();
                        break;
                    }
                }
            }
        }
    });

    let serve_result = ipc_server.serve(Arc::clone(&handler), shutdown.clone()).await;
    shutdown.cancel();
    let _ = watchdog.await;

    if let Some(gateway) = handler.take_gateway() {
        gateway.shutdown().await;
    }

    serve_result.map_err(|e| format!("IPC server error: {e}"))
}

fn resolve_initial_context(
    explicit_root: Option<&Path>,
    bootstrap_path: Option<&Path>,
) -> Result<Option<KilnContext>, String> {
    if let Some(root_path) = explicit_root {
        let kiln_root = KilnRoot::new(root_path.to_path_buf())
            .map_err(|e| format!("invalid --kiln-root path: {e}"))?;
        return KilnContext::open(kiln_root).map(Some);
    }

    let Some(bp) = bootstrap_path else {
        return Ok(None);
    };

    match KilnRoot::load_bootstrap(bp) {
        Ok(Some(root_path)) => match KilnRoot::new(root_path).map_err(|e| e.to_string()).and_then(KilnContext::open) {
            Ok(ctx) => Ok(Some(ctx)),
            Err(err) => {
                eprintln!("warning: starting unconfigured; failed to initialize KilnRoot from {}: {err}", bp.display());
                Ok(None)
            }
        },
        Ok(None) => Ok(None),
        Err(err) => {
            eprintln!("warning: starting unconfigured; failed to read bootstrap {}: {err}", bp.display());
            Ok(None)
        }
    }
}

fn settings_file_path(root: &KilnRoot) -> PathBuf {
    root.config_dir().join("settings.json")
}

fn require_context(state: &DaemonState) -> Result<&KilnContext, RpcError> {
    state
        .context
        .as_ref()
        .ok_or_else(|| RpcError::invalid_request("kiln_root is not configured"))
}

fn require_context_mut(state: &mut DaemonState) -> Result<&mut KilnContext, RpcError> {
    state
        .context
        .as_mut()
        .ok_or_else(|| RpcError::invalid_request("kiln_root is not configured"))
}

fn required_str<'a>(params: &'a Value, field: &str) -> Result<&'a str, RpcError> {
    params
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params(format!("missing or invalid string field '{field}'")))
}

fn required_non_empty_str<'a>(params: &'a Value, field: &str) -> Result<&'a str, RpcError> {
    let val = required_str(params, field)?.trim();
    if val.is_empty() {
        return Err(RpcError::invalid_params(format!(
            "field '{field}' must not be empty"
        )));
    }
    Ok(val)
}

fn optional_pid(params: &Value, field: &str) -> Result<Option<u32>, RpcError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => required_pid(params, field).map(Some),
    }
}

fn required_pid(params: &Value, field: &str) -> Result<u32, RpcError> {
    let raw = params
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| RpcError::invalid_params(format!("field '{field}' must be a positive integer PID")))?;
    let pid = u32::try_from(raw)
        .ok()
        .filter(|&v| v > 0)
        .ok_or_else(|| RpcError::invalid_params(format!("field '{field}' must be a valid non-zero PID")))?;
    Ok(pid)
}

fn validate_and_normalize_app_id(raw: &str) -> Result<String, RpcError> {
    let normalized = raw.trim().to_ascii_lowercase();
    kiln_core::validate_app_id(&normalized)
        .map_err(|e| RpcError::invalid_params(e.to_string()))?;
    Ok(normalized)
}

fn parse_route_target(params: &Value) -> Result<UpstreamTarget, RpcError> {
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
                return Err(RpcError::invalid_params("field 'port' must be greater than 0"));
            }
            Ok(UpstreamTarget::HttpBackend { port })
        }
        (None, Some(s)) => {
            let dir = s.as_str().map(str::trim).filter(|v| !v.is_empty()).ok_or_else(|| {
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

fn merge_json_object(target: &mut Value, patch: &serde_json::Map<String, Value>) {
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

fn copy_sitecustomize_if_present(root: &KilnRoot) -> Result<(), String> {
    let Some(source) = find_sitecustomize_source() else {
        return Ok(());
    };
    let dest_dir = root.shims_dir().join("python");
    fs::create_dir_all(&dest_dir)
        .map_err(|e| format!("failed to create shim dir {}: {e}", dest_dir.display()))?;
    let dest = dest_dir.join("sitecustomize.py");
    if let (Ok(canon_src), Ok(canon_dst)) = (fs::canonicalize(&source), fs::canonicalize(&dest)) {
        if canon_src == canon_dst {
            return Ok(());
        }
    }
    fs::copy(&source, &dest).map_err(|e| {
        format!(
            "failed to copy {} to {}: {e}",
            source.display(),
            dest.display()
        )
    })?;
    Ok(())
}

fn find_sitecustomize_source() -> Option<PathBuf> {
    let exe_path = std::env::current_exe().ok()?;
    let mut current = exe_path.parent();
    for _ in 0..MAX_SHIM_SEARCH_DEPTH {
        let dir = current?;
        let candidate = dir.join("shims").join("python").join("sitecustomize.py");
        if candidate.is_file() {
            return Some(candidate);
        }
        current = dir.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_and_normalize_app_id_matches_canonical_rules() {
        assert_eq!(
            validate_and_normalize_app_id("Demo-App_1").unwrap(),
            "demo-app_1"
        );
        let max_valid = "a".repeat(kiln_core::MAX_APP_ID_LEN);
        assert_eq!(
            validate_and_normalize_app_id(&max_valid).unwrap(),
            max_valid
        );

        let too_long = "a".repeat(kiln_core::MAX_APP_ID_LEN + 1);
        for bad in ["", "..", "a..b", "a b", "-lead", "_lead", "a/b", "a\\b", too_long.as_str()] {
            assert!(
                validate_and_normalize_app_id(bad).is_err(),
                "expected app_id {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn required_and_optional_pid_validate_positive_u32() {
        assert_eq!(optional_pid(&json!({}), "pid").unwrap(), None);
        assert_eq!(optional_pid(&json!({ "pid": null }), "pid").unwrap(), None);
        assert_eq!(optional_pid(&json!({ "pid": 42 }), "pid").unwrap(), Some(42));
        assert!(optional_pid(&json!({ "pid": 0 }), "pid").is_err());
        assert!(required_pid(&json!({}), "pid").is_err());
        assert!(required_pid(&json!({ "pid": "42" }), "pid").is_err());
        assert!(required_pid(&json!({ "pid": u64::from(u32::MAX) + 1 }), "pid").is_err());
    }
}
