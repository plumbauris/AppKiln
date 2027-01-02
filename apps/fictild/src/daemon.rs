use crate::companion::CompanionSessionManager;
use crate::jobs::{OnboardingJobManager, SettingsProvider};
use crate::rpc::security::SecurityCoordinator;
use crate::rpc::{require_context, settings_file_path};
use crate::studio_assistant::StudioAssistantManager;
use crate::supervisor::{GatewayHolder, ManagedAppSupervisor};
use crate::updater::{resolve_default_source_config, UpdateCoordinator};
use crate::widget_host::WidgetHostManager;
use crate::window_hub::WindowHub;
use async_trait::async_trait;
use fictil_core::{FictilRoot, RegistryDb, Settings};
use fictil_gateway::GatewayServer;
use fictil_host::ShortcutRoots;
use fictil_ipc::{DaemonStatus, IpcError, IpcServer, RpcError, RpcHandler};
use fictil_sandbox::{RuntimeCatalog, RuntimeManager, WinUserlandSandbox};
use fictil_window::WallpaperThemeTokens;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

const DEFAULT_IDLE_EXIT_SECS: u64 = 10;
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(250);
pub(crate) const SHUTDOWN_FLUSH_DELAY: Duration = Duration::from_millis(25);
const SHUTDOWN_IMPORT_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_HOST_OP_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_JOB_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_COMPANION_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_STUDIO_ASSISTANT_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SHIM_SEARCH_DEPTH: usize = 6;

pub struct DaemonConfig {
    pub pipe_name: String,
    pub explicit_fictil_root: Option<PathBuf>,
    pub bootstrap_path: Option<PathBuf>,
    pub idle_secs_override: Option<u64>,
    pub shortcut_roots_override: Option<ShortcutRoots>,
    pub autostart_subkey_override: Option<String>,
}

pub(crate) struct FictilContext {
    pub(crate) root: FictilRoot,
    pub(crate) registry: Arc<StdMutex<RegistryDb>>,
    pub(crate) settings: Settings,
    pub(crate) runtime_manager: RuntimeManager,
}

impl FictilContext {
    pub(crate) fn open(root: FictilRoot) -> Result<Self, String> {
        root.ensure_layout()
            .map_err(|e| format!("failed to initialize FictilRoot layout: {e}"))?;
        let registry = RegistryDb::open(&root.registry_path())
            .map_err(|e| format!("failed to open registry.db: {e}"))?;
        let settings_path = settings_file_path(&root);
        let settings = Settings::load_or_default(&settings_path)
            .map_err(|e| format!("failed to load settings.json: {e}"))?;
        copy_sitecustomize_if_present(&root)?;
        let runtime_manager =
            RuntimeManager::new(root.clone(), RuntimeCatalog::default_windows_x64());

        Ok(Self {
            root,
            registry: Arc::new(StdMutex::new(registry)),
            settings,
            runtime_manager,
        })
    }
}

pub(crate) struct DaemonState {
    pub(crate) context: Option<FictilContext>,
    pub(crate) explicit_root: bool,
    pub(crate) bootstrap_path: Option<PathBuf>,
    pub(crate) idle_secs_override: Option<u64>,
    pub(crate) active_clients: HashMap<String, Option<u32>>,
    pub(crate) running_apps: HashMap<String, HashSet<u32>>,
    pub(crate) last_activity: Instant,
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

    #[allow(clippy::too_many_arguments)]
    fn is_idle(
        &self,
        has_active_jobs: bool,
        has_managed_apps: bool,
        has_active_widgets: bool,
        has_active_imports: bool,
        has_active_host_ops: bool,
        has_companion_sessions: bool,
        has_studio_assistant_turn: bool,
        has_active_update_download: bool,
    ) -> bool {
        self.active_clients.is_empty()
            && self.running_apps.is_empty()
            && !has_active_jobs
            && !has_managed_apps
            && !has_active_widgets
            && !has_active_imports
            && !has_active_host_ops
            && !has_companion_sessions
            && !has_studio_assistant_turn
            && !has_active_update_download
            && !self.tray_keep_alive()
    }

    pub(crate) fn touch_activity(&mut self) {
        self.last_activity = Instant::now();
    }

    pub(crate) fn prune_dead_pids(&mut self) -> bool {
        let mut pruned = false;
        self.active_clients.retain(|_, maybe_pid| match maybe_pid {
            Some(pid) if !fictil_sandbox::is_pid_alive(*pid) => {
                pruned = true;
                false
            }
            _ => true,
        });
        self.running_apps.retain(|_, pids| {
            let before = pids.len();
            pids.retain(|pid| fictil_sandbox::is_pid_alive(*pid));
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

    pub(crate) fn snapshot_status(
        &self,
        gateway_port: u16,
        pac_url: &str,
        managed_running_apps: Vec<String>,
    ) -> DaemonStatus {
        let mut running_set: HashSet<String> = self.running_apps.keys().cloned().collect();
        running_set.extend(managed_running_apps);
        let mut running_apps: Vec<String> = running_set.into_iter().collect();
        running_apps.sort();
        DaemonStatus {
            pid: std::process::id(),
            gateway_port,
            pac_url: pac_url.to_string(),
            fictil_root: self
                .context
                .as_ref()
                .map(|ctx| ctx.root.root().to_string_lossy().into_owned()),
            active_clients: self.active_clients.len(),
            running_apps,
        }
    }
}

pub(crate) struct InFlightGuard {
    pub(crate) counter: Arc<AtomicUsize>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) struct InstallGuard<'a> {
    pub(crate) flag: &'a AtomicBool,
    pub(crate) keep_armed: bool,
}

impl InstallGuard<'_> {
    pub(crate) fn disarm(&mut self) {
        self.keep_armed = true;
    }
}

impl Drop for InstallGuard<'_> {
    fn drop(&mut self) {
        if !self.keep_armed {
            self.flag.store(false, Ordering::SeqCst);
        }
    }
}

pub(crate) struct HostOpGuard<'a> {
    // Drop order is declaration order: decrement in_flight_host_ops before releasing the gate.
    _in_flight: InFlightGuard,
    _ds_read: tokio::sync::RwLockReadGuard<'a, ()>,
}

pub(crate) struct DaemonHandler {
    pub(crate) gateway: Arc<GatewayHolder>,
    pub(crate) supervisor: Arc<ManagedAppSupervisor>,
    pub(crate) widget_host: WidgetHostManager,
    pub(crate) jobs: OnboardingJobManager,
    pub(crate) window_hub: WindowHub,
    pub(crate) companion: CompanionSessionManager,
    pub(crate) studio_assistant: StudioAssistantManager,
    pub(crate) security: SecurityCoordinator,
    pub(crate) updater: Arc<UpdateCoordinator>,
    pub(crate) auto_check_started: AtomicBool,
    pub(crate) update_installing: AtomicBool,
    pub(crate) in_flight_imports: Arc<AtomicUsize>,
    pub(crate) in_flight_host_ops: Arc<AtomicUsize>,
    pub(crate) shortcut_roots_override: Option<ShortcutRoots>,
    pub(crate) autostart_subkey_override: Option<String>,
    pub(crate) shortcut_lock: Mutex<()>,
    pub(crate) autostart_lock: Mutex<()>,
    pub(crate) disk_saver_lock: Mutex<()>,
    pub(crate) disk_saver_gate: Arc<tokio::sync::RwLock<()>>,
    pub(crate) theme_tokens_cache: Mutex<Option<WallpaperThemeTokens>>,
    pub(crate) settings_cache: Arc<StdMutex<Settings>>,
    pub(crate) icon_upgrade_checked: Arc<StdMutex<HashSet<String>>>,
    pub(crate) shutdown: CancellationToken,
    pub(crate) state: Mutex<DaemonState>,
}

impl DaemonHandler {
    pub(crate) fn has_active_imports(&self) -> bool {
        self.in_flight_imports.load(Ordering::SeqCst) > 0
    }

    pub(crate) fn has_active_host_ops(&self) -> bool {
        self.in_flight_host_ops.load(Ordering::SeqCst) > 0
    }

    pub(crate) async fn begin_host_op(
        &self,
    ) -> Result<
        (
            FictilRoot,
            Settings,
            RuntimeManager,
            Arc<StdMutex<RegistryDb>>,
            HostOpGuard<'_>,
        ),
        RpcError,
    > {
        let ds_read = self.disk_saver_gate.try_read().map_err(|_| {
            RpcError::invalid_request("Disk Saver cleanup is currently running; retry shortly")
        })?;
        let mut state = self.state.lock().await;
        if self.supervisor.is_shutting_down() {
            return Err(RpcError::invalid_request("daemon is shutting down"));
        }
        if self.update_installing.load(Ordering::SeqCst) {
            return Err(RpcError::invalid_request(
                "an update installation is currently in progress",
            ));
        }
        state.touch_activity();
        let ctx = require_context(&state)?;
        self.in_flight_host_ops.fetch_add(1, Ordering::SeqCst);
        let guard = HostOpGuard {
            _in_flight: InFlightGuard {
                counter: Arc::clone(&self.in_flight_host_ops),
            },
            _ds_read: ds_read,
        };
        Ok((
            ctx.root.clone(),
            ctx.settings.clone(),
            ctx.runtime_manager.clone(),
            Arc::clone(&ctx.registry),
            guard,
        ))
    }

    pub(crate) async fn resolve_shortcut_roots(&self) -> Result<ShortcutRoots, RpcError> {
        if let Some(ref override_roots) = self.shortcut_roots_override {
            return Ok(override_roots.clone());
        }
        tokio::task::spawn_blocking(ShortcutRoots::system_default)
            .await
            .map_err(|e| RpcError::internal(format!("resolve shortcut roots task failed: {e}")))?
            .map_err(|e| RpcError::internal(format!("failed to resolve shortcut roots: {e}")))
    }

    pub(crate) fn status_value(&self, state: &DaemonState) -> Result<Value, RpcError> {
        let managed = self.supervisor.running_app_ids();
        serde_json::to_value(state.snapshot_status(
            self.gateway.port(),
            self.gateway.pac_url(),
            managed,
        ))
        .map_err(|e| RpcError::internal(format!("failed to serialize status: {e}")))
    }

    pub(crate) async fn snapshot_context(
        &self,
    ) -> Result<(FictilRoot, Settings, RuntimeManager, Arc<StdMutex<RegistryDb>>), RpcError> {
        let mut state = self.state.lock().await;
        state.touch_activity();
        let ctx = require_context(&state)?;
        Ok((
            ctx.root.clone(),
            ctx.settings.clone(),
            ctx.runtime_manager.clone(),
            Arc::clone(&ctx.registry),
        ))
    }

    pub(crate) async fn touch_activity(&self) {
        let mut state = self.state.lock().await;
        state.touch_activity();
    }

    pub(crate) fn settings_provider(&self) -> SettingsProvider {
        let cache = Arc::clone(&self.settings_cache);
        Arc::new(move || {
            cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        })
    }
}

struct DaemonRpcAdapter(Arc<DaemonHandler>);

#[async_trait]
impl RpcHandler for DaemonRpcAdapter {
    async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.0.dispatch(method, params).await
    }
}

pub async fn run(config: DaemonConfig) -> Result<(), String> {
    // Bind the single-instance Named Pipe FIRST—before touching FictilRoot,
    // registry.db, shims, or the HTTP gateway—so a losing concurrent daemon
    // spawn exits immediately with zero filesystem, SQLite, or port side effects.
    let ipc_server = IpcServer::bind(&config.pipe_name).map_err(|e| match e {
        IpcError::Io(io_err) => format!("failed to bind IPC pipe {}: {io_err}", config.pipe_name),
        other => format!("failed to bind IPC pipe {}: {other}", config.pipe_name),
    })?;

    let explicit_root = config.explicit_fictil_root.is_some();
    let initial_context = resolve_initial_context(
        config.explicit_fictil_root.as_deref(),
        config.bootstrap_path.as_deref(),
    )?;

    let gateway_server = GatewayServer::start()
        .await
        .map_err(|e| format!("failed to start fictil-gateway: {e}"))?;
    let gateway = Arc::new(GatewayHolder::new(gateway_server));
    let shutdown = CancellationToken::new();

    let initial_settings = initial_context
        .as_ref()
        .map(|ctx| ctx.settings.clone())
        .unwrap_or_default();
    let initial_driver = initial_context
        .as_ref()
        .map(|ctx| Arc::new(WinUserlandSandbox::new(ctx.root.clone(), ctx.settings.clone())));
    let supervisor = Arc::new(ManagedAppSupervisor::new(
        initial_driver,
        Arc::clone(&gateway),
        config.pipe_name.clone(),
        shutdown.clone(),
    ));
    let widget_host =
        WidgetHostManager::new(config.pipe_name.clone(), gateway.pac_url().to_string());
    let jobs = OnboardingJobManager::new();
    let window_hub = WindowHub::new();
    let companion = CompanionSessionManager::new();
    let studio_assistant = StudioAssistantManager::new();
    let updater = Arc::new(UpdateCoordinator::new(
        env!("CARGO_PKG_VERSION"),
        &initial_settings,
        resolve_default_source_config(),
    ));
    let in_flight_imports = Arc::new(AtomicUsize::new(0));
    let in_flight_host_ops = Arc::new(AtomicUsize::new(0));

    let has_initial_context = initial_context.is_some();
    let handler = Arc::new(DaemonHandler {
        gateway: Arc::clone(&gateway),
        supervisor: Arc::clone(&supervisor),
        widget_host: widget_host.clone(),
        jobs: jobs.clone(),
        window_hub: window_hub.clone(),
        companion: companion.clone(),
        studio_assistant: studio_assistant.clone(),
        security: SecurityCoordinator::default(),
        updater: Arc::clone(&updater),
        auto_check_started: AtomicBool::new(false),
        update_installing: AtomicBool::new(false),
        in_flight_imports: Arc::clone(&in_flight_imports),
        in_flight_host_ops: Arc::clone(&in_flight_host_ops),
        shortcut_roots_override: config.shortcut_roots_override,
        autostart_subkey_override: config.autostart_subkey_override,
        shortcut_lock: Mutex::new(()),
        autostart_lock: Mutex::new(()),
        disk_saver_lock: Mutex::new(()),
        disk_saver_gate: Arc::new(tokio::sync::RwLock::new(())),
        theme_tokens_cache: Mutex::new(None),
        settings_cache: Arc::new(StdMutex::new(initial_settings)),
        icon_upgrade_checked: Arc::new(StdMutex::new(HashSet::new())),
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

    if has_initial_context {
        handler.ensure_auto_check_scheduler();
        handler.spawn_widget_auto_restore();
    }

    // Wire live gateway egress audit events into registry.db & deduplicated UI alert queue.
    {
        let weak_handler = Arc::downgrade(&handler);
        let runtime_handle = tokio::runtime::Handle::current();
        gateway.set_network_audit_sink(Some(Arc::new(move |event| {
            if let Some(strong) = weak_handler.upgrade() {
                runtime_handle.spawn(async move {
                    strong.record_network_audit_and_alert(event).await;
                });
            }
        })));
    }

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
                    let has_jobs = watchdog_handler.jobs.has_active_jobs();
                    let has_managed = watchdog_handler.supervisor.has_running_apps();
                    let has_widgets = watchdog_handler.widget_host.has_active_widgets();
                    let has_imports = watchdog_handler.has_active_imports();
                    let has_host_ops = watchdog_handler.has_active_host_ops();
                    let has_companion = watchdog_handler.companion.has_active_sessions();
                    let has_studio = watchdog_handler.studio_assistant.has_active_turn();
                    let has_update_download = watchdog_handler.updater.is_downloading();
                    state.prune_dead_pids();
                    if !state.is_idle(
                        has_jobs,
                        has_managed,
                        has_widgets,
                        has_imports,
                        has_host_ops,
                        has_companion,
                        has_studio,
                        has_update_download,
                    ) {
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

    let serve_result = ipc_server
        .serve(
            Arc::new(DaemonRpcAdapter(Arc::clone(&handler))),
            shutdown.clone(),
        )
        .await;
    shutdown.cancel();
    handler.updater.cancel_download();
    let _ = watchdog.await;

    // Prevent any in-flight import or finishing onboarding job from starting/adopting
    // new resources, drain active imports and host ops briefly, cancel all active jobs/Companion/Studio assistant turns cleanly,
    // then terminate every managed app tree and runner child.
    supervisor.begin_shutdown();
    wait_for_counter_to_drain(&in_flight_imports, SHUTDOWN_IMPORT_WAIT_TIMEOUT).await;
    wait_for_counter_to_drain(&in_flight_host_ops, SHUTDOWN_HOST_OP_WAIT_TIMEOUT).await;
    jobs.cancel_all_and_wait(SHUTDOWN_JOB_WAIT_TIMEOUT).await;
    companion
        .cancel_all_and_wait(SHUTDOWN_COMPANION_WAIT_TIMEOUT)
        .await;
    studio_assistant
        .cancel_and_wait(SHUTDOWN_STUDIO_ASSISTANT_WAIT_TIMEOUT)
        .await;
    widget_host.shutdown().await;
    supervisor.shutdown_all().await;
    window_hub.clear_all();

    if let Some(gateway_server) = gateway.take() {
        gateway_server.shutdown().await;
    }

    serve_result.map_err(|e| format!("IPC server error: {e}"))
}

/// When migrating from legacy `AppKiln` (`%LOCALAPPDATA%\AppKiln\bootstrap.json`)
/// to `Fictil` (`%LOCALAPPDATA%\Fictil\bootstrap.json`), returns the sibling legacy
/// bootstrap path inside the same base directory so existing users keep their data
/// directory without being sent back through onboarding.
fn legacy_appkiln_bootstrap_path(bootstrap_path: &Path) -> Option<PathBuf> {
    let file_name = bootstrap_path.file_name()?.to_str()?;
    if !file_name.eq_ignore_ascii_case("bootstrap.json") {
        return None;
    }
    let parent = bootstrap_path.parent()?;
    let parent_name = parent.file_name()?.to_str()?;
    if !parent_name.eq_ignore_ascii_case("Fictil") {
        return None;
    }
    let base = parent.parent()?;
    Some(base.join("AppKiln").join("bootstrap.json"))
}

fn resolve_initial_context(
    explicit_root: Option<&Path>,
    bootstrap_path: Option<&Path>,
) -> Result<Option<FictilContext>, String> {
    if let Some(root_path) = explicit_root {
        let fictil_root = FictilRoot::new(root_path.to_path_buf())
            .map_err(|e| format!("invalid --fictil-root path: {e}"))?;
        return FictilContext::open(fictil_root).map(Some);
    }

    let Some(bp) = bootstrap_path else {
        return Ok(None);
    };

    match FictilRoot::load_bootstrap(bp) {
        Ok(Some(root_path)) => match FictilRoot::new(root_path)
            .map_err(|e| e.to_string())
            .and_then(FictilContext::open)
        {
            Ok(ctx) => Ok(Some(ctx)),
            Err(err) => {
                eprintln!(
                    "warning: starting unconfigured; failed to initialize FictilRoot from {}: {err}",
                    bp.display()
                );
                Ok(None)
            }
        },
        Ok(None) => {
            if let Some(legacy_bp) = legacy_appkiln_bootstrap_path(bp) {
                if let Ok(Some(root_path)) = FictilRoot::load_bootstrap(&legacy_bp) {
                    match FictilRoot::new(root_path.clone())
                        .map_err(|e| e.to_string())
                        .and_then(FictilContext::open)
                    {
                        Ok(ctx) => {
                            let _ = FictilRoot::save_bootstrap(bp, &root_path);
                            return Ok(Some(ctx));
                        }
                        Err(err) => {
                            eprintln!(
                                "warning: failed to migrate legacy bootstrap {}: {err}",
                                legacy_bp.display()
                            );
                        }
                    }
                }
            }
            Ok(None)
        }
        Err(err) => {
            eprintln!(
                "warning: starting unconfigured; failed to read bootstrap {}: {err}",
                bp.display()
            );
            Ok(None)
        }
    }
}

async fn wait_for_counter_to_drain(counter: &AtomicUsize, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while counter.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

pub(crate) fn current_utc_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let secs_of_day = secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn copy_sitecustomize_if_present(root: &FictilRoot) -> Result<(), String> {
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
    use crate::rpc::{
        optional_pid, parse_import_source, parse_runtime_kind, required_pid, settings_file_path,
        validate_and_normalize_app_id, DaemonHostActions,
    };
    use crate::supervisor::ServeMode;
    use fictil_agent::{ImportSource, StudioHostActions};
    use fictil_core::{AppKind, AppRecord, AppState, FictilManifest, SecretStore, WidgetLayer};
    use fictil_sandbox::RuntimeKind;
    use serde_json::json;

    #[test]
    fn validate_and_normalize_app_id_matches_canonical_rules() {
        assert_eq!(
            validate_and_normalize_app_id("Demo-App_1").unwrap(),
            "demo-app_1"
        );
        let max_valid = "a".repeat(fictil_core::MAX_APP_ID_LEN);
        assert_eq!(
            validate_and_normalize_app_id(&max_valid).unwrap(),
            max_valid
        );

        let too_long = "a".repeat(fictil_core::MAX_APP_ID_LEN + 1);
        for bad in [
            "",
            "..",
            "a..b",
            "a b",
            "-lead",
            "_lead",
            "a/b",
            "a\\b",
            too_long.as_str(),
        ] {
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

    #[test]
    fn parse_runtime_kind_accepts_core_aliases() {
        assert_eq!(parse_runtime_kind("uv").unwrap(), RuntimeKind::Uv);
        assert_eq!(parse_runtime_kind("NODE").unwrap(), RuntimeKind::Node);
        assert_eq!(parse_runtime_kind("pnpm").unwrap(), RuntimeKind::Pnpm);
        assert_eq!(parse_runtime_kind("mingit").unwrap(), RuntimeKind::MinGit);
        assert_eq!(parse_runtime_kind("git").unwrap(), RuntimeKind::MinGit);
        assert!(parse_runtime_kind("ruby").is_err());
    }

    #[test]
    fn parse_import_source_accepts_recipe_and_validates_recipe_id() {
        let src = parse_import_source(&json!({
            "source_type": "recipe",
            "recipe_id": " omni-tools ",
        }))
        .unwrap();
        assert_eq!(
            src,
            ImportSource::Recipe {
                recipe_id: "omni-tools".into(),
            }
        );
        assert!(parse_import_source(&json!({ "source_type": "recipe" })).is_err());
        assert!(
            parse_import_source(&json!({ "source_type": "recipe", "recipe_id": "  " })).is_err()
        );
    }

    #[tokio::test]
    async fn run_disk_saver_rejects_active_operations_and_blocks_concurrent_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let root_path = tmp.path().join("Fictil");
        let fictil_root = FictilRoot::new(root_path).unwrap();
        let ctx = FictilContext::open(fictil_root).unwrap();
        let initial_settings = ctx.settings.clone();
        let initial_driver = Arc::new(WinUserlandSandbox::new(
            ctx.root.clone(),
            ctx.settings.clone(),
        ));
        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let shutdown = CancellationToken::new();
        let supervisor = Arc::new(ManagedAppSupervisor::new(
            Some(initial_driver),
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-ds-unit".into(),
            shutdown.clone(),
        ));
        let handler = Arc::new(DaemonHandler {
            gateway: Arc::clone(&gateway),
            supervisor: Arc::clone(&supervisor),
            widget_host: WidgetHostManager::new(
                r"\\.\pipe\fictild-ds-unit".into(),
                gateway.pac_url().to_string(),
            ),
            jobs: OnboardingJobManager::new(),
            window_hub: WindowHub::new(),
            companion: CompanionSessionManager::new(),
            studio_assistant: StudioAssistantManager::new(),
            security: SecurityCoordinator::default(),
            updater: Arc::new(UpdateCoordinator::new(
                "0.1.0",
                &initial_settings,
                resolve_default_source_config(),
            )),
            auto_check_started: AtomicBool::new(false),
            update_installing: AtomicBool::new(false),
            in_flight_imports: Arc::new(AtomicUsize::new(0)),
            in_flight_host_ops: Arc::new(AtomicUsize::new(0)),
            shortcut_roots_override: None,
            autostart_subkey_override: None,
            shortcut_lock: Mutex::new(()),
            autostart_lock: Mutex::new(()),
            disk_saver_lock: Mutex::new(()),
            disk_saver_gate: Arc::new(tokio::sync::RwLock::new(())),
            theme_tokens_cache: Mutex::new(None),
            settings_cache: Arc::new(StdMutex::new(initial_settings)),
            icon_upgrade_checked: Arc::new(StdMutex::new(HashSet::new())),
            shutdown,
            state: Mutex::new(DaemonState {
                context: Some(ctx),
                explicit_root: true,
                bootstrap_path: None,
                idle_secs_override: None,
                active_clients: HashMap::new(),
                running_apps: HashMap::new(),
                last_activity: Instant::now(),
            }),
        });

        // 1. Active import rejects Disk Saver.
        handler.in_flight_imports.fetch_add(1, Ordering::SeqCst);
        let err = handler.handle_run_disk_saver().await.unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(err.message.contains("import"), "unexpected error: {err}");
        handler.in_flight_imports.fetch_sub(1, Ordering::SeqCst);

        // 2. Active onboarding job rejects Disk Saver.
        handler.jobs.insert_active_job_for_test("job-1", "demo");
        let err = handler.handle_run_disk_saver().await.unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(
            err.message.contains("onboarding"),
            "unexpected error: {err}"
        );
        handler.jobs.remove_job_for_test("job-1");

        // 3. Active host op (holding read gate + in_flight_host_ops) rejects Disk Saver.
        let host_op = handler.begin_host_op().await.unwrap();
        let err = handler.handle_run_disk_saver().await.unwrap_err();
        assert_eq!(err.code, -32600);
        drop(host_op);

        // 4. Active Companion maintenance guard rejects Disk Saver.
        let maint = handler.companion.begin_maintenance("demo").unwrap();
        let err = handler.handle_run_disk_saver().await.unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(
            err.message.contains("Companion"),
            "unexpected error: {err}"
        );
        drop(maint);

        // 5. Companion Rebuilding status (even without maintenance guard) rejects Disk Saver.
        let open_guard = handler.companion.begin_maintenance("demo").unwrap();
        handler
            .companion
            .open_session_under_guard(
                &open_guard,
                &supervisor,
                "demo",
                "Demo",
                AppKind::Web,
                ServeMode::DevServer,
                false,
                vec![],
                None,
            )
            .unwrap();
        drop(open_guard);
        let (_plan, close_guard) = handler.companion.begin_close("demo").unwrap().unwrap();
        drop(close_guard);
        let err = handler.handle_run_disk_saver().await.unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(
            err.message.contains("Companion"),
            "unexpected error: {err}"
        );
        handler.companion.finish_close("demo");

        // 6. While Disk Saver holds the exclusive gate, concurrent launch/import/host/Companion ops
        //    and register_running_app are rejected cleanly without deadlocking.
        let ds_write = handler.disk_saver_gate.write().await;
        for (method, params) in [
            ("launch_app", json!({ "app_id": "demo" })),
            (
                "import_source",
                json!({ "source_type": "template", "template_id": "blank-web" }),
            ),
            ("open_companion_session", json!({ "app_id": "demo" })),
            ("close_companion_session", json!({ "app_id": "demo" })),
            (
                "send_companion_message",
                json!({ "app_id": "demo", "prompt": "hi" }),
            ),
            ("trigger_app_rebuild", json!({ "app_id": "demo" })),
            (
                "rollback_app_snapshot",
                json!({ "app_id": "demo", "target_rev": "HEAD" }),
            ),
            ("ensure_runtime", json!({ "kind": "node" })),
            (
                "register_running_app",
                json!({ "app_id": "demo", "pid": 1234 }),
            ),
            ("run_disk_saver", json!({})),
        ] {
            let err = handler.dispatch(method, params).await.unwrap_err();
            assert_eq!(err.code, -32600, "{method} returned unexpected error: {err}");
        }
        drop(ds_write);

        // 7. Once everything is idle, Disk Saver runs cleanly.
        let ok = handler.handle_run_disk_saver().await.unwrap();
        assert_eq!(ok["reclaimed_bytes"], 0);

        // 8. set_autostart rejects cleanly once shutdown has begun without touching registry.
        supervisor.begin_shutdown();
        let err = handler
            .handle_set_autostart(json!({
                "enabled": true,
                "studio_exe": r"C:\Program Files\Fictil\fictil-studio.exe"
            }))
            .await
            .unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(
            err.message.contains("shutting down"),
            "unexpected error: {err}"
        );
        assert_eq!(handler.in_flight_host_ops.load(Ordering::SeqCst), 0);

        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }

    #[tokio::test]
    async fn studio_assistant_list_apps_redacts_app_secret_and_send_checks_shutdown() {
        let tmp = tempfile::tempdir().unwrap();
        let root_path = tmp.path().join("Fictil");
        let fictil_root = FictilRoot::new(root_path).unwrap();
        let ctx = FictilContext::open(fictil_root.clone()).unwrap();
        let sandbox_dir = fictil_root.try_sandbox_dir("secret-app").unwrap();
        fs::create_dir_all(&sandbox_dir).unwrap();
        let app_secret = "sk-per-app-only-secret-777";
        SecretStore::set_secret(
            &fictil_root.try_app_secrets_path("secret-app").unwrap(),
            "APP_ONLY_TOKEN",
            app_secret,
        )
        .unwrap();
        {
            let guard = ctx.registry.lock().unwrap();
            let now = current_utc_rfc3339();
            guard
                .upsert_app(&AppRecord {
                    id: "secret-app".into(),
                    sync_id: None,
                    name: "Secret App".into(),
                    state: AppState::Importing,
                    kind: AppKind::Web,
                    sandbox_path: sandbox_dir,
                    shortcut_paths: vec![],
                    installed_tag: None,
                    created_at: now.clone(),
                    updated_at: now,
                })
                .unwrap();
        }
        let initial_settings = ctx.settings.clone();
        let initial_driver = Arc::new(WinUserlandSandbox::new(
            ctx.root.clone(),
            ctx.settings.clone(),
        ));
        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let shutdown = CancellationToken::new();
        let supervisor = Arc::new(ManagedAppSupervisor::new(
            Some(initial_driver),
            Arc::clone(&gateway),
            r"\\.\pipe\fictild-studio-redact-unit".into(),
            shutdown.clone(),
        ));
        let handler = Arc::new(DaemonHandler {
            gateway: Arc::clone(&gateway),
            supervisor: Arc::clone(&supervisor),
            widget_host: WidgetHostManager::new(
                r"\\.\pipe\fictild-studio-redact-unit".into(),
                gateway.pac_url().to_string(),
            ),
            jobs: OnboardingJobManager::new(),
            window_hub: WindowHub::new(),
            companion: CompanionSessionManager::new(),
            studio_assistant: StudioAssistantManager::new(),
            security: SecurityCoordinator::default(),
            updater: Arc::new(UpdateCoordinator::new(
                "0.1.0",
                &initial_settings,
                resolve_default_source_config(),
            )),
            auto_check_started: AtomicBool::new(false),
            update_installing: AtomicBool::new(false),
            in_flight_imports: Arc::new(AtomicUsize::new(0)),
            in_flight_host_ops: Arc::new(AtomicUsize::new(0)),
            shortcut_roots_override: None,
            autostart_subkey_override: None,
            shortcut_lock: Mutex::new(()),
            autostart_lock: Mutex::new(()),
            disk_saver_lock: Mutex::new(()),
            disk_saver_gate: Arc::new(tokio::sync::RwLock::new(())),
            theme_tokens_cache: Mutex::new(None),
            settings_cache: Arc::new(StdMutex::new(initial_settings)),
            icon_upgrade_checked: Arc::new(StdMutex::new(HashSet::new())),
            shutdown,
            state: Mutex::new(DaemonState {
                context: Some(ctx),
                explicit_root: true,
                bootstrap_path: None,
                idle_secs_override: None,
                active_clients: HashMap::new(),
                running_apps: HashMap::new(),
                last_activity: Instant::now(),
            }),
        });

        handler.jobs.insert_failed_job_for_test(
            "job-secret-1",
            "secret-app",
            &format!("boom token={app_secret} fictil-tok-ephemeral123"),
        );

        let host = DaemonHostActions {
            handler: Arc::clone(&handler),
        };
        let listed = host.list_apps().await.unwrap();
        let entry = listed["apps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "secret-app")
            .unwrap();
        let err_text = entry["latest_onboarding_job"]["error"].as_str().unwrap();
        assert!(
            !err_text.contains(app_secret),
            "per-app secret leaked in list_apps job error: {err_text}"
        );
        assert!(
            !err_text.contains("fictil-tok-ephemeral123"),
            "BYOK token leaked in list_apps job error: {err_text}"
        );
        assert!(err_text.contains("boom token="));

        // Once shutdown begins, send_studio_assistant_message must reject cleanly via begin_host_op().
        supervisor.begin_shutdown();
        let err = handler
            .handle_send_studio_assistant_message(json!({ "prompt": "hi" }))
            .await
            .unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(
            err.message.contains("shutting down"),
            "unexpected error: {err}"
        );
        assert_eq!(handler.in_flight_host_ops.load(Ordering::SeqCst), 0);
        assert!(!handler.studio_assistant.has_active_turn());

        if let Some(server) = gateway.take() {
            server.shutdown().await;
        }
    }

    async fn build_test_handler_with_ready_update(
        pipe_name: &str,
        tampered_exe: bool,
    ) -> (tempfile::TempDir, Arc<DaemonHandler>, FictilRoot) {
        let tmp = tempfile::tempdir().unwrap();
        let fictil_root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        let ctx = FictilContext::open(fictil_root.clone()).unwrap();
        let initial_settings = ctx.settings.clone();
        let initial_driver = Arc::new(WinUserlandSandbox::new(
            ctx.root.clone(),
            ctx.settings.clone(),
        ));
        let gw = GatewayServer::start().await.unwrap();
        let gateway = Arc::new(GatewayHolder::new(gw));
        let shutdown = CancellationToken::new();
        let supervisor = Arc::new(ManagedAppSupervisor::new(
            Some(initial_driver),
            Arc::clone(&gateway),
            pipe_name.into(),
            shutdown.clone(),
        ));
        let source = fictil_host::UpdateSourceConfig {
            releases_api_url: "http://127.0.0.1:9/releases".into(),
            allow_loopback_http: true,
            min_installer_bytes: 64,
        };
        let updater = Arc::new(UpdateCoordinator::new("0.1.0", &initial_settings, source));
        let version_dir = fictil_host::updates_root_dir(&fictil_root).join("0.2.0");
        fs::create_dir_all(&version_dir).unwrap();
        let exe_path = version_dir.join("Fictil.Studio_0.2.0_x64-setup.exe");
        if !tampered_exe {
            let mut bytes = b"MZ".to_vec();
            bytes.resize(128, b'A');
            fs::write(&exe_path, &bytes).unwrap();
        } else {
            fs::write(&exe_path, b"NOT_A_PE_FILE").unwrap();
        }
        let release = fictil_host::ReleaseCandidate {
            version: "0.2.0".into(),
            tag_name: "v0.2.0".into(),
            name: "Fictil v0.2.0".into(),
            notes: "notes".into(),
            published_at: Some("2027-01-01T08:00:00Z".into()),
            html_url: "https://github.com/plumbauris/Fictil/releases/tag/v0.2.0".into(),
            is_prerelease: false,
            installer_asset: Some(fictil_host::InstallerAssetInfo {
                name: "Fictil.Studio_0.2.0_x64-setup.exe".into(),
                download_url: "https://github.com/plumbauris/Fictil/releases/download/v0.2.0/Fictil.Studio_0.2.0_x64-setup.exe".into(),
                size_bytes: 128,
                api_sha256: None,
                checksum_asset_url: None,
                has_checksum_anchor: false,
            }),
        };
        let record = fictil_host::DownloadedUpdateRecord {
            version: "0.2.0".into(),
            channel: fictil_core::UpdateChannel::Stable,
            asset_name: "Fictil.Studio_0.2.0_x64-setup.exe".into(),
            file_path: exe_path.to_string_lossy().into_owned(),
            file_size_bytes: 128,
            sha256: "0".repeat(64),
            checksum_status: fictil_host::ChecksumStatus::Verified,
        };
        updater.set_ready_download_for_test(release, record);

        let handler = Arc::new(DaemonHandler {
            gateway: Arc::clone(&gateway),
            supervisor: Arc::clone(&supervisor),
            widget_host: WidgetHostManager::new(
                pipe_name.into(),
                gateway.pac_url().to_string(),
            ),
            jobs: OnboardingJobManager::new(),
            window_hub: WindowHub::new(),
            companion: CompanionSessionManager::new(),
            studio_assistant: StudioAssistantManager::new(),
            security: SecurityCoordinator::default(),
            updater,
            auto_check_started: AtomicBool::new(false),
            update_installing: AtomicBool::new(false),
            in_flight_imports: Arc::new(AtomicUsize::new(0)),
            in_flight_host_ops: Arc::new(AtomicUsize::new(0)),
            shortcut_roots_override: None,
            autostart_subkey_override: None,
            shortcut_lock: Mutex::new(()),
            autostart_lock: Mutex::new(()),
            disk_saver_lock: Mutex::new(()),
            disk_saver_gate: Arc::new(tokio::sync::RwLock::new(())),
            theme_tokens_cache: Mutex::new(None),
            settings_cache: Arc::new(StdMutex::new(initial_settings)),
            icon_upgrade_checked: Arc::new(StdMutex::new(HashSet::new())),
            shutdown,
            state: Mutex::new(DaemonState {
                context: Some(ctx),
                explicit_root: true,
                bootstrap_path: None,
                idle_secs_override: None,
                active_clients: HashMap::new(),
                running_apps: HashMap::new(),
                last_activity: Instant::now(),
            }),
        });
        (tmp, handler, fictil_root)
    }

    #[tokio::test]
    async fn install_downloaded_update_hard_blocks_mutating_ops_even_with_allow_stop() {
        let (_tmp, handler, _root) =
            build_test_handler_with_ready_update(r"\\.\pipe\fictild-upd-hardblock", false).await;
        let allow_params = json!({ "allowStopRunningApps": true });

        // 1. Disk Saver gate write lock held.
        let ds_write = handler.disk_saver_gate.write().await;
        let err = handler
            .dispatch("install_downloaded_update", allow_params.clone())
            .await
            .unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(err.message.contains("Disk Saver"), "unexpected: {err}");
        drop(ds_write);

        // 2. Active import.
        handler.in_flight_imports.fetch_add(1, Ordering::SeqCst);
        let err = handler
            .dispatch("install_downloaded_update", allow_params.clone())
            .await
            .unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(err.message.contains("import"), "unexpected: {err}");
        handler.in_flight_imports.fetch_sub(1, Ordering::SeqCst);

        // 3. Active host op.
        handler.in_flight_host_ops.fetch_add(1, Ordering::SeqCst);
        let err = handler
            .dispatch("install_downloaded_update", allow_params.clone())
            .await
            .unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(err.message.contains("host"), "unexpected: {err}");
        handler.in_flight_host_ops.fetch_sub(1, Ordering::SeqCst);

        // 4. Active onboarding job.
        handler.jobs.insert_active_job_for_test("job-upd-1", "demo");
        let err = handler
            .dispatch("install_downloaded_update", allow_params.clone())
            .await
            .unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(err.message.contains("onboarding"), "unexpected: {err}");
        handler.jobs.remove_job_for_test("job-upd-1");

        // 5. Active Companion activity.
        let maint = handler.companion.begin_maintenance("demo").unwrap();
        let err = handler
            .dispatch("install_downloaded_update", allow_params.clone())
            .await
            .unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(err.message.contains("Companion"), "unexpected: {err}");
        drop(maint);

        // 6. Active Studio assistant turn.
        handler.studio_assistant.set_active_turn_for_test(true);
        let err = handler
            .dispatch("install_downloaded_update", allow_params.clone())
            .await
            .unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(
            err.message.contains("Studio assistant"),
            "unexpected: {err}"
        );
        handler.studio_assistant.set_active_turn_for_test(false);

        // 7. Concurrent / duplicate install_downloaded_update is rejected atomically.
        handler.update_installing.store(true, Ordering::SeqCst);
        let err = handler
            .dispatch("install_downloaded_update", allow_params)
            .await
            .unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(
            err.message.contains("already in progress"),
            "unexpected: {err}"
        );
        // Host ops and app launches must also be blocked atomically while update installation is active.
        let host_err = handler.begin_host_op().await.err().unwrap();
        assert_eq!(host_err.code, -32600);
        assert!(
            host_err.message.contains("update installation"),
            "unexpected: {host_err}"
        );
        let launch_err = handler
            .dispatch("launch_app", json!({ "app_id": "demo" }))
            .await
            .unwrap_err();
        assert_eq!(launch_err.code, -32600);
        assert!(
            launch_err.message.contains("update installation"),
            "unexpected: {launch_err}"
        );
        for (method, params) in [
            ("check_for_updates", json!({ "force": true })),
            ("download_update", json!({})),
            ("skip_update_version", json!({ "version": "0.2.0" })),
            ("open_companion_session", json!({ "app_id": "demo" })),
            ("close_companion_session", json!({ "app_id": "demo" })),
            (
                "send_companion_message",
                json!({ "app_id": "demo", "prompt": "hi" }),
            ),
            ("trigger_app_rebuild", json!({ "app_id": "demo" })),
            (
                "rollback_app_snapshot",
                json!({ "app_id": "demo", "target_rev": "HEAD" }),
            ),
            ("ensure_runtime", json!({ "kind": "node" })),
        ] {
            let blocked_err = handler.dispatch(method, params).await.unwrap_err();
            assert_eq!(
                blocked_err.code, -32600,
                "{method} returned unexpected code: {blocked_err}"
            );
            assert_eq!(
                blocked_err.message,
                "an update installation is currently in progress",
                "{method} returned unexpected message: {blocked_err}"
            );
        }
        assert_eq!(handler.in_flight_host_ops.load(Ordering::SeqCst), 0);
        handler.update_installing.store(false, Ordering::SeqCst);

        if let Some(server) = handler.gateway.take() {
            server.shutdown().await;
        }
    }

    #[tokio::test]
    async fn install_downloaded_update_requires_confirmation_when_running_apps_exist() {
        let (_tmp, handler, root) =
            build_test_handler_with_ready_update(r"\\.\pipe\fictild-upd-confirm", true).await;
        {
            let state = handler.state.lock().await;
            let ctx = state.context.as_ref().unwrap();
            let guard = ctx.registry.lock().unwrap();
            let now = current_utc_rfc3339();
            for (id, name) in [("flatnotes", "Flatnotes"), ("omni-tools", "Omni-Tools")] {
                guard
                    .upsert_app(&AppRecord {
                        id: id.into(),
                        sync_id: None,
                        name: name.into(),
                        state: AppState::Installed,
                        kind: AppKind::Web,
                        sandbox_path: root.try_sandbox_dir(id).unwrap(),
                        shortcut_paths: vec![],
                        installed_tag: Some("v1".into()),
                        created_at: now.clone(),
                        updated_at: now.clone(),
                    })
                    .unwrap();
            }
        }
        handler
            .supervisor
            .insert_running_app_for_test("flatnotes", AppKind::Web);
        handler
            .supervisor
            .insert_running_app_for_test("omni-tools", AppKind::Web);

        for params in [json!({}), json!({ "allowStopRunningApps": false })] {
            let err = handler
                .dispatch("install_downloaded_update", params)
                .await
                .unwrap_err();
            assert_eq!(err.code, -32600);
            assert_eq!(
                err.message,
                "RUNNING_APPS_CONFIRM_REQUIRED:2:Flatnotes,Omni-Tools"
            );
            assert_eq!(
                handler.supervisor.running_app_ids(),
                vec!["flatnotes".to_string(), "omni-tools".to_string()],
                "apps must not be stopped before confirmation"
            );
        }

        // Launch-before-shutdown ordering: when allowStopRunningApps is true but
        // installer verification fails, managed apps MUST remain running AND state
        // must revert from ReadyToInstall back to Available so user can re-download.
        let err = handler
            .dispatch(
                "install_downloaded_update",
                json!({ "allowStopRunningApps": true }),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, -32600);
        assert_eq!(
            handler.supervisor.running_app_ids(),
            vec!["flatnotes".to_string(), "omni-tools".to_string()],
            "apps must remain running if installer verification/launch fails"
        );
        let after_fail = handler
            .dispatch("get_update_state", json!({}))
            .await
            .unwrap();
        assert_eq!(after_fail["status"], "available");
        assert!(after_fail["downloadedUpdate"].is_null());

        // With no ready installer left (even while managed apps are running),
        // missing-installer error must fire BEFORE RUNNING_APPS_CONFIRM_REQUIRED.
        let missing_err = handler
            .dispatch("install_downloaded_update", json!({}))
            .await
            .unwrap_err();
        assert_eq!(missing_err.code, -32600);
        assert_eq!(
            missing_err.message,
            "no verified update installer is ready to install"
        );
        assert_eq!(
            handler.supervisor.running_app_ids(),
            vec!["flatnotes".to_string(), "omni-tools".to_string()],
            "apps must remain running when no ready installer exists"
        );

        // Post-launch teardown stops managed apps WITHOUT cancelling shutdown synchronously,
        // so IpcServer flushes the RPC response before shutdown fires after SHUTDOWN_FLUSH_DELAY.
        handler.complete_update_install_shutdown().await;
        assert!(handler.supervisor.running_app_ids().is_empty());
        assert!(
            !handler.shutdown.is_cancelled(),
            "shutdown token must not be cancelled synchronously before IPC flush"
        );
        tokio::time::timeout(Duration::from_secs(1), handler.shutdown.cancelled())
            .await
            .expect("shutdown token should cancel asynchronously after flush delay");

        if let Some(server) = handler.gateway.take() {
            server.shutdown().await;
        }
    }

    #[tokio::test]
    async fn update_settings_and_skip_update_version_link_to_updater() {
        let (_tmp, handler, root) =
            build_test_handler_with_ready_update(r"\\.\pipe\fictild-upd-settings", false).await;

        let skipped = handler
            .dispatch("skip_update_version", json!({ "version": " 0.2.0 " }))
            .await
            .unwrap();
        assert_eq!(skipped["skippedVersion"], "0.2.0");
        assert_eq!(
            Settings::load_or_default(&settings_file_path(&root))
                .unwrap()
                .skipped_update_version
                .as_deref(),
            Some("0.2.0")
        );

        let cleared = handler
            .dispatch("skip_update_version", json!({ "version": null }))
            .await
            .unwrap();
        assert!(cleared["skippedVersion"].is_null());

        let switched = handler
            .dispatch(
                "update_settings",
                json!({
                    "updateChannel": "preview",
                    "autoUpdateEnabled": false,
                    "skippedUpdateVersion": " 0.3.0-beta.1 ",
                }),
            )
            .await
            .unwrap();
        assert_eq!(switched["updateChannel"], "preview");
        assert_eq!(switched["autoUpdateEnabled"], false);
        assert_eq!(switched["skippedUpdateVersion"], "0.3.0-beta.1");

        let state = handler
            .dispatch("get_update_state", json!({}))
            .await
            .unwrap();
        assert_eq!(state["channel"], "preview");
        assert_eq!(state["autoUpdateEnabled"], false);
        assert_eq!(state["skippedVersion"], "0.3.0-beta.1");
        assert_eq!(state["status"], "idle");
        assert!(state["availableRelease"].is_null());
        assert!(state["downloadedUpdate"].is_null());

        if let Some(server) = handler.gateway.take() {
            server.shutdown().await;
        }
    }

    #[tokio::test]
    async fn set_fictil_root_same_channel_resets_updater_state() {
        let (tmp, handler, _root_a) =
            build_test_handler_with_ready_update(r"\\.\pipe\fictild-upd-root-switch", false).await;
        let before = handler
            .dispatch("get_update_state", json!({}))
            .await
            .unwrap();
        assert_eq!(before["channel"], "stable");
        assert_eq!(before["status"], "ready_to_install");
        assert!(before["downloadedUpdate"].is_object());

        let root_b_path = tmp.path().join("FictilB");
        handler
            .dispatch(
                "set_fictil_root",
                json!({ "root": root_b_path.to_string_lossy() }),
            )
            .await
            .unwrap();

        let after = handler
            .dispatch("get_update_state", json!({}))
            .await
            .unwrap();
        assert_eq!(after["channel"], "stable");
        assert_eq!(after["status"], "idle");
        assert!(after["availableRelease"].is_null());
        assert!(after["downloadedUpdate"].is_null());
        assert!(after["lastCheckedAt"].is_null());

        if let Some(server) = handler.gateway.take() {
            server.shutdown().await;
        }
    }

    #[test]
    fn daemon_state_is_idle_respects_active_update_download_and_widgets() {
        let state = DaemonState {
            context: None,
            explicit_root: true,
            bootstrap_path: None,
            idle_secs_override: None,
            active_clients: HashMap::new(),
            running_apps: HashMap::new(),
            last_activity: Instant::now(),
        };
        assert!(state.is_idle(false, false, false, false, false, false, false, false));
        assert!(!state.is_idle(false, false, true, false, false, false, false, false));
        assert!(!state.is_idle(false, false, false, false, false, false, false, true));
    }

    #[tokio::test]
    async fn widget_rpcs_persist_layout_layer_lock_companion_and_reject_native_gui() {
        let (_tmp, handler, root) =
            build_test_handler_with_ready_update(r"\\.\pipe\fictild-widget-unit", false).await;

        let web_sb = root.try_sandbox_dir("desk-note").unwrap();
        fs::create_dir_all(web_sb.join("workspace").join("dist")).unwrap();
        fs::write(
            web_sb.join("workspace").join("dist").join("index.html"),
            "<h1>Note</h1>",
        )
        .unwrap();
        let mut web_manifest = FictilManifest::sample_web("desk-note", "Desk Note");
        web_manifest.widget = Some(fictil_core::WidgetSpec {
            min_width: 240,
            min_height: 160,
            default_width: 300,
            default_height: 220,
            transparent: true,
            default_layer: WidgetLayer::Desktop,
        });
        web_manifest
            .save(&web_sb.join("fictil.manifest.json"))
            .unwrap();

        let gui_sb = root.try_sandbox_dir("native-tool").unwrap();
        fs::create_dir_all(gui_sb.join("workspace")).unwrap();

        {
            let state = handler.state.lock().await;
            let ctx = state.context.as_ref().unwrap();
            let guard = ctx.registry.lock().unwrap();
            let now = current_utc_rfc3339();
            guard
                .upsert_app(&AppRecord {
                    id: "desk-note".into(),
                    sync_id: None,
                    name: "Desk Note".into(),
                    state: AppState::Installed,
                    kind: AppKind::Web,
                    sandbox_path: web_sb,
                    shortcut_paths: vec![],
                    installed_tag: Some("v1".into()),
                    created_at: now.clone(),
                    updated_at: now.clone(),
                })
                .unwrap();
            guard
                .upsert_app(&AppRecord {
                    id: "native-tool".into(),
                    sync_id: None,
                    name: "Native Tool".into(),
                    state: AppState::Installed,
                    kind: AppKind::NativeGui,
                    sandbox_path: gui_sb,
                    shortcut_paths: vec![],
                    installed_tag: Some("v1".into()),
                    created_at: now.clone(),
                    updated_at: now,
                })
                .unwrap();
        }

        // 1. list_widgets returns only Web apps with accurate static/backend & manifest metadata.
        let listed = handler.dispatch("list_widgets", json!({})).await.unwrap();
        let items = listed["widgets"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["app_id"], "desk-note");
        assert_eq!(items[0]["width"], 300);
        assert_eq!(items[0]["height"], 220);
        assert_eq!(items[0]["declared_widget"], true);
        assert_eq!(items[0]["requires_backend"], false);
        assert_eq!(items[0]["enabled"], false);
        assert_eq!(items[0]["active"], false);

        // 2. Native GUI app is rejected by widget mutation RPCs.
        let native_err = handler
            .dispatch("enable_widget", json!({ "app_id": "native-tool" }))
            .await
            .unwrap_err();
        assert_eq!(native_err.code, -32600);
        assert!(
            native_err.message.contains("native GUI"),
            "unexpected: {native_err}"
        );

        // 3. update_widget_layout clamps to minWidth/minHeight & opacity [0.25, 1.0].
        let updated = handler
            .dispatch(
                "update_widget_layout",
                json!({
                    "app_id": "desk-note",
                    "x": 120,
                    "y": 80,
                    "width": 100,
                    "height": 90,
                    "monitor_id": "\\\\.\\DISPLAY1",
                    "opacity": 0.1,
                }),
            )
            .await
            .unwrap();
        assert_eq!(updated["x"], 120);
        assert_eq!(updated["y"], 80);
        assert_eq!(updated["width"], 240);
        assert_eq!(updated["height"], 160);
        assert_eq!(updated["monitor_id"], "\\\\.\\DISPLAY1");
        assert!((updated["opacity"].as_f64().unwrap() - 0.25).abs() < 1e-6);

        // 4. set_widget_layer and set_widget_locked persist.
        let layered = handler
            .dispatch(
                "set_widget_layer",
                json!({ "app_id": "desk-note", "layer": "top" }),
            )
            .await
            .unwrap();
        assert_eq!(layered["layer"], "top");

        let locked = handler
            .dispatch(
                "set_widget_locked",
                json!({ "app_id": "desk-note", "locked": true }),
            )
            .await
            .unwrap();
        assert_eq!(locked["locked"], true);

        // 5. Runner widget toggle/layout events update registry.db.
        handler
            .dispatch(
                "report_runner_event",
                json!({
                    "app_id": "desk-note",
                    "pid": 1234,
                    "event": { "event": "widget_layer_toggled" }
                }),
            )
            .await
            .unwrap();
        handler
            .dispatch(
                "report_runner_event",
                json!({
                    "app_id": "desk-note",
                    "pid": 1234,
                    "event": { "event": "widget_lock_toggled" }
                }),
            )
            .await
            .unwrap();
        let after_events = handler.dispatch("list_widgets", json!({})).await.unwrap();
        assert_eq!(after_events["widgets"][0]["layer"], "desktop");
        assert_eq!(after_events["widgets"][0]["locked"], false);

        // 6. open_widget_companion queues companion open request.
        handler
            .dispatch("open_widget_companion", json!({ "app_id": "desk-note" }))
            .await
            .unwrap();
        let polled = handler
            .dispatch("poll_companion_requests", json!({}))
            .await
            .unwrap();
        assert_eq!(polled["requests"][0]["app_id"], "desk-note");

        // 7. disable_widget succeeds cleanly even when widget-host isn't running.
        let disabled = handler
            .dispatch("disable_widget", json!({ "app_id": "desk-note" }))
            .await
            .unwrap();
        assert_eq!(disabled["enabled"], false);
        assert_eq!(disabled["active"], false);

        if let Some(server) = handler.gateway.take() {
            server.shutdown().await;
        }
    }

    #[test]
    fn resolve_initial_context_migrates_legacy_appkiln_bootstrap_automatically() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_local_app_data = tmp.path().join("LocalAppData");
        let legacy_bp = fake_local_app_data.join("AppKiln").join("bootstrap.json");
        let fictil_bp = fake_local_app_data.join("Fictil").join("bootstrap.json");
        let existing_root = tmp.path().join("MyDataRoot");

        FictilRoot::save_bootstrap(&legacy_bp, &existing_root).unwrap();
        assert!(!fictil_bp.exists());

        let ctx = resolve_initial_context(None, Some(&fictil_bp))
            .unwrap()
            .expect("should inherit root from legacy AppKiln bootstrap.json");
        assert_eq!(ctx.root.root(), existing_root.as_path());
        assert_eq!(
            FictilRoot::load_bootstrap(&fictil_bp).unwrap().as_deref(),
            Some(existing_root.as_path()),
            "migrated root should be persisted into Fictil/bootstrap.json"
        );
    }
}
