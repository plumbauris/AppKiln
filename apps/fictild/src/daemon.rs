use crate::app_runner::{
    app_requires_backend, is_reparse_or_symlink, is_safe_file_within, load_and_normalize_manifest,
    redact_byok_token_patterns, GatewayHolder, LaunchOutcome, ManagedAppSupervisor, RebuildOutcome,
    ServeMode,
};
use crate::companion::{CompanionSessionManager, StartCompanionTurnParams};
use crate::jobs::{OnboardingJobManager, OnboardingJobSnapshot, OnReadyCallback, SettingsProvider, StartJobParams};
use crate::studio_assistant::{StartStudioTurnParams, StudioAssistantManager};
use crate::updater::{
    resolve_default_source_config, UpdateCoordinator, UpdateCoordinatorError,
};
use crate::widget_host::{AddWidgetRequest, WidgetHostManager};
use crate::window_hub::{validate_local_pipe_name, WindowHub};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use fictil_agent::{
    build_provider_for_target, detect_all_local_clis, fetch_provider_models_with_cli_path,
    import_source_with_options, list_builtin_templates, list_curated_recipes, scan_workspace,
    touches_dependency_manifest, AgentError, ApprovalDecision, ApprovalRequest, ImportResult,
    ImportSource, LlmProvider, SecretSubmission, StudioAppSandboxTarget, StudioHostActions,
    StudioImportAppRequest, StudioStartedJobRef,
};
use fictil_core::{
    normalize_download_dir, normalize_skipped_update_version, AiConfig, AiProviderKind, AppKind,
    AppRecord, AppState, FictilCoreError, FictilManifest, FictilRoot, ManifestCommand, ReadinessSpec,
    RegistryDb, SecretRedactor, SecretRequirement, SecretStore, Settings, SourceMeta, ThemeMode,
    UiLanguage, WidgetLayer, WidgetRecord, WindowSpec,
};
use fictil_gateway::{GatewayServer, UpstreamTarget};
use fictil_host::{
    create_app_shortcuts, ensure_app_icon, get_autostart_command_in_subkey,
    inspect_storage_usage, is_generated_fallback_icon, prune_disk_saver, remove_shortcuts,
    restore_autostart_command_in_subkey, set_autostart_in_subkey, HostError, IconSource,
    ShortcutOptions, ShortcutRequest, ShortcutRoots, AUTOSTART_RUN_SUBKEY, AUTOSTART_VALUE_NAME,
};
use fictil_ipc::{DaemonStatus, IpcError, IpcServer, RpcError, RpcHandler};
use fictil_sandbox::{RuntimeCatalog, RuntimeKind, RuntimeManager, WinUserlandSandbox};
use fictil_snapshot::{RollbackReport, SnapshotEngine};
use fictil_window::{
    sample_system_wallpaper_theme, warm_clay_fallback_tokens, BorderStyle, BrowserErrorEntry,
    PickedElementInfo, RunnerEventPayload, WallpaperThemeTokens, WindowMode, MAX_BORDER_WIDTH_PX,
    MIN_BORDER_WIDTH_PX,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

const DEFAULT_IDLE_EXIT_SECS: u64 = 10;
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(250);
const SHUTDOWN_FLUSH_DELAY: Duration = Duration::from_millis(25);
const SHUTDOWN_IMPORT_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_HOST_OP_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_JOB_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_COMPANION_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_STUDIO_ASSISTANT_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const RESET_STUDIO_ASSISTANT_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const DELETE_JOB_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const DELETE_COMPANION_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const ROLLBACK_COMPANION_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_COMPANION_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const DELETE_DIR_MAX_RETRIES: usize = 10;
const DELETE_DIR_RETRY_DELAY: Duration = Duration::from_millis(100);
const MAX_SHIM_SEARCH_DEPTH: usize = 6;
const MAX_PILL_ICON_BYTES: u64 = 256 * 1024;

pub struct DaemonConfig {
    pub pipe_name: String,
    pub explicit_fictil_root: Option<PathBuf>,
    pub bootstrap_path: Option<PathBuf>,
    pub idle_secs_override: Option<u64>,
    pub shortcut_roots_override: Option<ShortcutRoots>,
    pub autostart_subkey_override: Option<String>,
}

struct FictilContext {
    root: FictilRoot,
    registry: Arc<StdMutex<RegistryDb>>,
    settings: Settings,
    runtime_manager: RuntimeManager,
}

impl FictilContext {
    fn open(root: FictilRoot) -> Result<Self, String> {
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

struct DaemonState {
    context: Option<FictilContext>,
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

    fn touch_activity(&mut self) {
        self.last_activity = Instant::now();
    }

    fn prune_dead_pids(&mut self) -> bool {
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

    fn snapshot_status(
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

struct InFlightGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

struct InstallGuard<'a> {
    flag: &'a AtomicBool,
    keep_armed: bool,
}

impl InstallGuard<'_> {
    fn disarm(&mut self) {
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

#[derive(Clone, Debug, Serialize)]
struct RollbackAppResult {
    report: RollbackReport,
    deps_synced: bool,
    relaunched: bool,
    rebuild_warning: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
struct InstallAppResult {
    app: AppRecord,
    installed_tag: String,
    tag_created: bool,
    icon_path: String,
    icon_source: IconSource,
    shortcut_paths: Vec<String>,
    static_built: bool,
}

#[derive(Clone, Debug, Serialize)]
struct UpdateShortcutsResult {
    app: AppRecord,
    shortcut_paths: Vec<String>,
    removed_shortcuts: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
struct UninstallAppResult {
    ok: bool,
    app_id: String,
    removed_shortcuts: Vec<String>,
    reclaimed_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
struct ThemeTokensResponse {
    mode: ThemeMode,
    tokens: WallpaperThemeTokens,
}

#[derive(Clone, Debug, Serialize)]
struct WidgetSummary {
    app_id: String,
    app_name: String,
    app_state: AppState,
    enabled: bool,
    active: bool,
    x: Option<i32>,
    y: Option<i32>,
    width: u32,
    height: u32,
    min_width: u32,
    min_height: u32,
    monitor_id: Option<String>,
    layer: WidgetLayer,
    locked: bool,
    opacity: f64,
    transparent: bool,
    requires_backend: bool,
    has_static_build: bool,
    declared_widget: bool,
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

struct HostOpGuard<'a> {
    // Drop order is declaration order: decrement in_flight_host_ops before releasing the gate.
    _in_flight: InFlightGuard,
    _ds_read: tokio::sync::RwLockReadGuard<'a, ()>,
}

struct DaemonHandler {
    gateway: Arc<GatewayHolder>,
    supervisor: Arc<ManagedAppSupervisor>,
    widget_host: WidgetHostManager,
    jobs: OnboardingJobManager,
    window_hub: WindowHub,
    companion: CompanionSessionManager,
    studio_assistant: StudioAssistantManager,
    updater: Arc<UpdateCoordinator>,
    auto_check_started: AtomicBool,
    update_installing: AtomicBool,
    in_flight_imports: Arc<AtomicUsize>,
    in_flight_host_ops: Arc<AtomicUsize>,
    shortcut_roots_override: Option<ShortcutRoots>,
    autostart_subkey_override: Option<String>,
    shortcut_lock: Mutex<()>,
    autostart_lock: Mutex<()>,
    disk_saver_lock: Mutex<()>,
    disk_saver_gate: Arc<tokio::sync::RwLock<()>>,
    theme_tokens_cache: Mutex<Option<WallpaperThemeTokens>>,
    settings_cache: Arc<StdMutex<Settings>>,
    icon_upgrade_checked: Arc<StdMutex<HashSet<String>>>,
    shutdown: CancellationToken,
    state: Mutex<DaemonState>,
}

impl DaemonHandler {
    fn has_active_imports(&self) -> bool {
        self.in_flight_imports.load(Ordering::SeqCst) > 0
    }

    fn has_active_host_ops(&self) -> bool {
        self.in_flight_host_ops.load(Ordering::SeqCst) > 0
    }

    async fn begin_host_op(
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

    async fn resolve_shortcut_roots(&self) -> Result<ShortcutRoots, RpcError> {
        if let Some(ref override_roots) = self.shortcut_roots_override {
            return Ok(override_roots.clone());
        }
        tokio::task::spawn_blocking(ShortcutRoots::system_default)
            .await
            .map_err(|e| RpcError::internal(format!("resolve shortcut roots task failed: {e}")))?
            .map_err(|e| RpcError::internal(format!("failed to resolve shortcut roots: {e}")))
    }
    fn status_value(&self, state: &DaemonState) -> Result<Value, RpcError> {
        let managed = self.supervisor.running_app_ids();
        serde_json::to_value(state.snapshot_status(
            self.gateway.port(),
            self.gateway.pac_url(),
            managed,
        ))
        .map_err(|e| RpcError::internal(format!("failed to serialize status: {e}")))
    }

    async fn snapshot_context(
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

    async fn touch_activity(&self) {
        let mut state = self.state.lock().await;
        state.touch_activity();
    }

    fn settings_provider(&self) -> SettingsProvider {
        let cache = Arc::clone(&self.settings_cache);
        Arc::new(move || {
            cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        })
    }

    async fn handle_import_source(&self, params: Value) -> Result<Value, RpcError> {
        let _ds_read = self.disk_saver_gate.try_read().map_err(|_| {
            RpcError::invalid_request("Disk Saver cleanup is currently running; retry shortly")
        })?;
        let source = parse_import_source(&params)?;
        let preferred_name = optional_trimmed_str(&params, "name")?;

        // Increment `in_flight_imports` under `self.state` lock so `set_fictil_root`
        // and the idle-exit watchdog cannot race between snapshot and tracking.
        let (root, settings, runtime_manager, registry, _import_guard) = {
            let mut state = self.state.lock().await;
            if self.supervisor.is_shutting_down() || self.update_installing.load(Ordering::SeqCst) {
                return Err(RpcError::invalid_request("daemon is shutting down"));
            }
            state.touch_activity();
            let ctx = require_context(&state)?;
            self.in_flight_imports.fetch_add(1, Ordering::SeqCst);
            let guard = InFlightGuard {
                counter: Arc::clone(&self.in_flight_imports),
            };
            (
                ctx.root.clone(),
                ctx.settings.clone(),
                ctx.runtime_manager.clone(),
                Arc::clone(&ctx.registry),
                guard,
            )
        };
        let driver = self
            .supervisor
            .driver()
            .ok_or_else(|| RpcError::invalid_request("fictil_root is not configured"))?;
        let git_exe = match runtime_manager.resolve_installed(RuntimeKind::MinGit) {
            Some(path) => path,
            None if matches!(
                source,
                ImportSource::GitUrl { .. } | ImportSource::Recipe { .. }
            ) && !host_git_available()
                && runtime_manager.has_asset(RuntimeKind::MinGit) =>
            {
                runtime_manager
                    .ensure_runtime_with_options(
                        RuntimeKind::MinGit,
                        settings.mirror_preset,
                        &settings.mirror_config,
                        settings.inherit_system_proxy,
                        None,
                    )
                    .await
                    .unwrap_or_else(|_| PathBuf::from("git"))
            }
            None => PathBuf::from("git"),
        };
        let provider = build_optional_provider(&root, &settings);

        // Perform import I/O outside DaemonState lock so polling/control RPCs stay responsive.
        let imported = import_source_with_options(
            &root,
            &source,
            preferred_name.as_deref(),
            &git_exe,
            &settings.mirror_config,
            settings.inherit_system_proxy,
        )
        .await
        .map_err(|e| RpcError::invalid_request(e.to_string()))?;

        if self.supervisor.is_shutting_down() {
            let dir = imported.sandbox_dir.clone();
            let _ = tokio::task::spawn_blocking(move || remove_dir_all_with_retry(&dir)).await;
            return Err(RpcError::invalid_request("daemon is shutting down"));
        }

        let workspace_manifest = imported.workspace_dir.join("fictil.manifest.json");
        let initial_kind = if is_safe_file_within(&imported.sandbox_dir, &workspace_manifest) {
            fs::read_to_string(&workspace_manifest)
                .ok()
                .and_then(|raw| serde_json::from_str::<FictilManifest>(raw.trim_start_matches('\u{feff}')).ok())
                .map(|m| m.kind)
                .unwrap_or(AppKind::Web)
        } else {
            AppKind::Web
        };
        let now = current_utc_rfc3339();
        let record = AppRecord {
            id: imported.app_id.clone(),
            sync_id: None,
            name: imported.name.clone(),
            state: AppState::Importing,
            kind: initial_kind,
            sandbox_path: imported.sandbox_dir.clone(),
            shortcut_paths: vec![],
            installed_tag: None,
            created_at: now.clone(),
            updated_at: now,
        };
        {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .upsert_app(&record)
                .map_err(|e| RpcError::internal(format!("failed to insert app record: {e}")))?;
        }

        let app_id = imported.app_id.clone();
        let on_ready = make_on_ready_callback(Arc::clone(&registry));

        let job_id = self.jobs.start_job(StartJobParams {
            root,
            settings,
            settings_provider: self.settings_provider(),
            driver,
            git_exe,
            provider,
            imported,
            supervisor: Arc::clone(&self.supervisor),
            on_ready,
        });

        self.touch_activity().await;
        Ok(json!({
            "job_id": job_id,
            "app_id": app_id,
        }))
    }

    async fn handle_retry_onboarding(&self, params: Value) -> Result<Value, RpcError> {
        let _ds_read = self.disk_saver_gate.try_read().map_err(|_| {
            RpcError::invalid_request("Disk Saver cleanup is currently running; retry shortly")
        })?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;

        let (root, settings, runtime_manager, registry, _import_guard) = {
            let mut state = self.state.lock().await;
            if self.supervisor.is_shutting_down() || self.update_installing.load(Ordering::SeqCst) {
                return Err(RpcError::invalid_request("daemon is shutting down"));
            }
            state.touch_activity();
            let ctx = require_context(&state)?;
            self.in_flight_imports.fetch_add(1, Ordering::SeqCst);
            let guard = InFlightGuard {
                counter: Arc::clone(&self.in_flight_imports),
            };
            (
                ctx.root.clone(),
                ctx.settings.clone(),
                ctx.runtime_manager.clone(),
                Arc::clone(&ctx.registry),
                guard,
            )
        };

        let record = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read registry: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?
        };
        if record.state != AppState::Importing {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is already in '{:?}' state and does not need onboarding retry",
                record.state
            )));
        }

        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        let workspace_dir = sandbox_dir.join("workspace");
        let sandbox_ok = fs::symlink_metadata(&sandbox_dir)
            .map(|m| m.is_dir() && !is_reparse_or_symlink(&m))
            .unwrap_or(false);
        let workspace_ok = fs::symlink_metadata(&workspace_dir)
            .map(|m| m.is_dir() && !is_reparse_or_symlink(&m))
            .unwrap_or(false);
        if !sandbox_ok || !workspace_ok {
            return Err(RpcError::invalid_request(format!(
                "sandbox workspace for app '{app_id}' is missing or invalid; uninstall and re-import"
            )));
        }

        let workspace_manifest = workspace_dir.join("fictil.manifest.json");
        let source_meta = if is_safe_file_within(&sandbox_dir, &workspace_manifest) {
            fs::read_to_string(&workspace_manifest)
                .ok()
                .and_then(|raw| {
                    serde_json::from_str::<FictilManifest>(raw.trim_start_matches('\u{feff}')).ok()
                })
                .map(|m| m.source)
        } else {
            None
        }
        .unwrap_or(SourceMeta {
            source_type: "local".into(),
            url: None,
            imported_at: record.created_at.clone(),
        });

        let driver = self
            .supervisor
            .driver()
            .ok_or_else(|| RpcError::invalid_request("fictil_root is not configured"))?;
        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let provider = build_optional_provider(&root, &settings);

        let imported = ImportResult {
            app_id: app_id.clone(),
            name: record.name,
            sandbox_dir,
            workspace_dir,
            source_meta,
        };
        let on_ready = make_on_ready_callback(Arc::clone(&registry));
        let job_id = self
            .jobs
            .start_job_if_no_active_for_app(StartJobParams {
                root,
                settings,
                settings_provider: self.settings_provider(),
                driver,
                git_exe,
                provider,
                imported,
                supervisor: Arc::clone(&self.supervisor),
                on_ready,
            })
            .map_err(RpcError::invalid_request)?;

        self.touch_activity().await;
        Ok(json!({
            "job_id": job_id,
            "app_id": app_id,
        }))
    }

    async fn handle_submit_app_secrets(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let job_id = optional_trimmed_str(&params, "job_id")?;
        let secrets = parse_string_map(&params, "secrets")?;
        let enable_byok_proxy = optional_bool(&params, "enable_byok_proxy")?.unwrap_or(false);

        let (root, settings, _, _) = self.snapshot_context().await?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }

        // Validate all secret keys up front before mutating DPAPI secrets or BYOK state.
        let mut validated_secrets: Vec<(String, String)> = Vec::with_capacity(secrets.len());
        let mut non_empty_secrets = HashMap::new();
        for (key, value) in secrets {
            let trimmed_key = key.trim();
            if trimmed_key.is_empty() || trimmed_key.contains('\0') || trimmed_key.contains('=') {
                return Err(RpcError::invalid_params(format!(
                    "invalid secret key name: {trimmed_key:?}"
                )));
            }
            if value.is_empty() {
                continue;
            }
            validated_secrets.push((trimmed_key.to_string(), value.clone()));
            non_empty_secrets.insert(trimmed_key.to_string(), value);
        }

        // Validate any target onboarding job before mutating DPAPI secrets or BYOK state.
        let has_waiting_job = self
            .jobs
            .can_submit_secrets(&app_id, job_id.as_deref())
            .map_err(RpcError::invalid_request)?;

        let secrets_path = root
            .try_app_secrets_path(&app_id)
            .map_err(|e| RpcError::internal(e.to_string()))?;
        for (key, value) in validated_secrets {
            SecretStore::set_secret(&secrets_path, &key, &value).map_err(|e| {
                RpcError::internal(format!("failed to persist app secret '{key}': {e}"))
            })?;
        }

        if enable_byok_proxy {
            self.supervisor
                .enable_byok_proxy(&root, &settings, &app_id)
                .map_err(RpcError::internal)?;
        } else if !has_waiting_job {
            self.supervisor.revoke_byok_proxy(&root, &app_id);
        }

        if has_waiting_job {
            self.jobs
                .try_submit_secrets(
                    &app_id,
                    job_id.as_deref(),
                    SecretSubmission {
                        env_values: non_empty_secrets,
                        enable_byok_proxy,
                    },
                )
                .map_err(RpcError::invalid_request)?;
        }

        let byok_enabled = self.supervisor.is_byok_enabled(&root, &app_id);
        Ok(json!({
            "ok": true,
            "byok_proxy_enabled": byok_enabled,
        }))
    }

    async fn handle_launch_app(&self, params: Value) -> Result<Value, RpcError> {
        let (root, settings, _, registry, _host_guard) = self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let open_window = optional_bool(&params, "open_window")?.unwrap_or(true);
        let switch_to_window = optional_bool(&params, "switch_to_window")?.unwrap_or(false);
        let app_state = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get_app(&app_id).ok().flatten().map(|r| r.state)
        };
        if app_state == Some(AppState::Uninstalling) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being uninstalled"
            )));
        }

        // Strict single-surface mutual exclusion (Section 5.3):
        // If the app is currently pinned as an active desktop widget:
        // - normal launch focuses & flashes the widget instead of opening a duplicate window
        // - explicit `switch_to_window: true` detaches the widget (keeping backend warm!) and opens standalone window.
        if self.widget_host.is_widget_active(&app_id) {
            if !switch_to_window && open_window {
                let _ = self.widget_host.focus_widget(&app_id, true).await;
                let (kind, serve_mode, origin, root_pid) = self
                    .supervisor
                    .app_runtime_info(&app_id)
                    .unwrap_or((
                        AppKind::Web,
                        ServeMode::StaticDist,
                        Some(GatewayServer::app_origin(&app_id)),
                        0,
                    ));
                self.touch_activity().await;
                let fallback_origin = GatewayServer::app_origin(&app_id);
                let outcome = LaunchOutcome {
                    app_id,
                    kind,
                    origin: origin.or(Some(fallback_origin)),
                    runner_pid: None,
                    root_pid,
                    serve_mode,
                    surface: Some("widget".to_string()),
                    widget_focused: true,
                };
                return serde_json::to_value(outcome).map_err(|e| {
                    RpcError::internal(format!("failed to serialize launch outcome: {e}"))
                });
            }
            if switch_to_window {
                {
                    let guard = registry
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Ok(Some(mut rec)) = guard.get_widget(&app_id) {
                        rec.enabled = false;
                        let _ = guard.upsert_widget(&rec);
                    }
                }
                let _ = self.widget_host.remove_widget(&app_id).await;
                self.window_hub.remove_control(&app_id);
            }
        }

        let outcome = self
            .supervisor
            .launch_app(
                &root,
                &settings,
                &app_id,
                app_state,
                open_window,
                false,
                &self.window_hub,
            )
            .await
            .map_err(|err| {
                if err == "manifest start command requires re-approval" {
                    RpcError::invalid_request(err)
                } else {
                    RpcError::internal(err)
                }
            })?;
        self.touch_activity().await;
        serde_json::to_value(outcome)
            .map_err(|e| RpcError::internal(format!("failed to serialize launch outcome: {e}")))
    }

    async fn handle_stop_app(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        if self.widget_host.is_widget_active(&app_id) {
            let _ = self.widget_host.remove_widget(&app_id).await;
            if let Ok((_, _, _, registry)) = self.snapshot_context().await {
                let guard = registry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Ok(Some(mut rec)) = guard.get_widget(&app_id) {
                    rec.enabled = false;
                    let _ = guard.upsert_widget(&rec);
                }
            }
        }
        self.supervisor
            .stop_app(&app_id)
            .await
            .map_err(RpcError::internal)?;
        self.window_hub.remove_control(&app_id);
        self.touch_activity().await;
        Ok(json!({ "ok": true }))
    }

    fn build_widget_summary(
        &self,
        root: &FictilRoot,
        app: &AppRecord,
        record: Option<&WidgetRecord>,
    ) -> WidgetSummary {
        let sandbox_dir = root
            .try_sandbox_dir(&app.id)
            .unwrap_or_else(|_| app.sandbox_path.clone());
        let manifest_opt = read_manifest_if_present(&sandbox_dir);
        let declared_widget = manifest_opt.as_ref().is_some_and(|m| m.widget.is_some());
        let has_static_build = manifest_opt.as_ref().is_some_and(|m| m.build.is_some());
        let requires_backend = manifest_opt
            .as_ref()
            .map(|m| app_requires_backend(&sandbox_dir, m, Some(app.state)))
            .unwrap_or(true);
        let spec = manifest_opt
            .as_ref()
            .map(FictilManifest::effective_widget_spec)
            .unwrap_or_default();
        let active = self.widget_host.is_widget_active(&app.id);
        let (enabled, x, y, width, height, monitor_id, layer, locked, opacity) = match record {
            Some(rec) => (
                rec.enabled,
                rec.x,
                rec.y,
                rec.width.max(spec.min_width),
                rec.height.max(spec.min_height),
                rec.monitor_id.clone(),
                rec.layer,
                rec.locked,
                rec.opacity.clamp(0.25, 1.0),
            ),
            None => (
                false,
                None,
                None,
                spec.default_width.max(spec.min_width),
                spec.default_height.max(spec.min_height),
                None,
                spec.default_layer,
                false,
                0.92,
            ),
        };
        WidgetSummary {
            app_id: app.id.clone(),
            app_name: app.name.clone(),
            app_state: app.state,
            enabled,
            active,
            x,
            y,
            width,
            height,
            min_width: spec.min_width,
            min_height: spec.min_height,
            monitor_id,
            layer,
            locked,
            opacity,
            transparent: spec.transparent,
            requires_backend,
            has_static_build,
            declared_widget,
        }
    }

    async fn resolve_current_theme_tokens(&self, mode: ThemeMode) -> WallpaperThemeTokens {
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

    async fn handle_list_widgets(&self) -> Result<Value, RpcError> {
        let (root, _, _, registry) = self.snapshot_context().await?;
        let (apps, widget_map) = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let apps = guard
                .list_apps()
                .map_err(|e| RpcError::internal(format!("failed to list apps: {e}")))?;
            let rows = guard
                .list_widgets()
                .map_err(|e| RpcError::internal(format!("failed to list widgets: {e}")))?;
            let map: HashMap<String, WidgetRecord> =
                rows.into_iter().map(|r| (r.app_id.clone(), r)).collect();
            (apps, map)
        };
        let widgets: Vec<WidgetSummary> = apps
            .iter()
            .filter(|a| a.kind == AppKind::Web && a.state != AppState::Uninstalling)
            .map(|app| self.build_widget_summary(&root, app, widget_map.get(&app.id)))
            .collect();
        Ok(json!({ "widgets": widgets }))
    }

    async fn enable_widget_internal(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        registry: &Arc<StdMutex<RegistryDb>>,
        app_id: &str,
    ) -> Result<WidgetSummary, RpcError> {
        let (app, existing_widget) = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let app = guard
                .get_app(app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?;
            let widget = guard
                .get_widget(app_id)
                .map_err(|e| RpcError::internal(format!("failed to read widget record: {e}")))?;
            (app, widget)
        };

        if app.kind != AppKind::Web {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is a native GUI app; only Web apps can be pinned as desktop widgets"
            )));
        }
        match app.state {
            AppState::Importing => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is still importing"
                )));
            }
            AppState::Uninstalling => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is being uninstalled"
                )));
            }
            AppState::Draft | AppState::Installed => {}
        }

        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let manifest =
            load_and_normalize_manifest(&sandbox_dir, app_id).map_err(RpcError::invalid_request)?;
        let spec = manifest.effective_widget_spec();

        let was_running_before = self.supervisor.app_state_snapshot(app_id).is_some();

        // Single-surface mutual exclusion: detach any open standalone window while keeping
        // the backend process & gateway route warm.
        self.supervisor
            .detach_standalone_window(app_id, &self.window_hub)
            .await;

        let launch_outcome = self
            .supervisor
            .launch_app(
                root,
                settings,
                app_id,
                Some(app.state),
                false,
                false,
                &self.window_hub,
            )
            .await
            .map_err(|err| {
                if err == "manifest start command requires re-approval" {
                    RpcError::invalid_request(err)
                } else {
                    RpcError::internal(self.supervisor.redact_text(root, app_id, &err))
                }
            })?;

        let origin = launch_outcome
            .origin
            .unwrap_or_else(|| GatewayServer::app_origin(app_id));

        let mut record = existing_widget.unwrap_or_else(|| WidgetRecord::from_spec(app_id, &spec));
        record.enabled = true;
        record.width = record.width.max(spec.min_width);
        record.height = record.height.max(spec.min_height);
        record.opacity = record.opacity.clamp(0.25, 1.0);

        let tokens = self.resolve_current_theme_tokens(settings.theme_mode).await;
        let theme_tokens_json = serde_json::to_value(&tokens).ok();
        let title = if app.name.trim().is_empty() {
            manifest.name.clone()
        } else {
            app.name.clone()
        };

        let added = match self
            .widget_host
            .add_widget(
                root,
                AddWidgetRequest {
                    app_id: app_id.to_string(),
                    title,
                    url: origin,
                    x: record.x,
                    y: record.y,
                    width: record.width,
                    height: record.height,
                    min_width: spec.min_width,
                    min_height: spec.min_height,
                    transparent: spec.transparent,
                    layer: record.layer,
                    locked: record.locked,
                    opacity: record.opacity,
                    theme_tokens: theme_tokens_json,
                },
            )
            .await
        {
            Ok(info) => info,
            Err(err) => {
                if !was_running_before {
                    let _ = self.supervisor.stop_app(app_id).await;
                }
                return Err(RpcError::internal(err));
            }
        };

        if let Some(bounds) = added.bounds {
            if record.x.is_none() || record.y.is_none() {
                record.x = Some(bounds.rect.left);
                record.y = Some(bounds.rect.top);
            }
        }

        self.window_hub.register_control(
            app_id,
            added.pid,
            added.hwnd,
            added.control_pipe,
            WindowMode::Widget,
        );
        if let Some(bounds) = added.bounds {
            self.window_hub.update_bounds(app_id, added.pid, bounds);
        }

        {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .upsert_widget(&record)
                .map_err(|e| RpcError::internal(format!("failed to persist widget state: {e}")))?;
        }

        Ok(self.build_widget_summary(root, &app, Some(&record)))
    }

    async fn disable_widget_internal(
        &self,
        root: &FictilRoot,
        registry: &Arc<StdMutex<RegistryDb>>,
        app_id: &str,
    ) -> Result<WidgetSummary, RpcError> {
        let (app, mut record) = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let app = guard
                .get_app(app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?;
            let existing = guard
                .get_widget(app_id)
                .map_err(|e| RpcError::internal(format!("failed to read widget record: {e}")))?;
            (app, existing)
        };

        if let Some(ref mut rec) = record {
            rec.enabled = false;
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .upsert_widget(rec)
                .map_err(|e| RpcError::internal(format!("failed to persist widget state: {e}")))?;
        }

        let _ = self.widget_host.remove_widget(app_id).await;
        self.window_hub.remove_control(app_id);
        let _ = self.supervisor.stop_app(app_id).await;

        Ok(self.build_widget_summary(root, &app, record.as_ref()))
    }

    async fn handle_enable_widget(&self, params: Value) -> Result<Value, RpcError> {
        let (root, settings, _, registry, _host_guard) = self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let summary = self
            .enable_widget_internal(&root, &settings, &registry, &app_id)
            .await?;
        self.touch_activity().await;
        serde_json::to_value(summary)
            .map_err(|e| RpcError::internal(format!("failed to serialize widget summary: {e}")))
    }

    async fn handle_disable_widget(&self, params: Value) -> Result<Value, RpcError> {
        let (root, _, _, registry, _host_guard) = self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let summary = self.disable_widget_internal(&root, &registry, &app_id).await?;
        self.touch_activity().await;
        serde_json::to_value(summary)
            .map_err(|e| RpcError::internal(format!("failed to serialize widget summary: {e}")))
    }

    async fn handle_update_widget_layout(&self, params: Value) -> Result<Value, RpcError> {
        let (root, _, _, registry) = self.snapshot_context().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let x = optional_i32(&params, "x")?;
        let y = optional_i32(&params, "y")?;
        let width = optional_u32(&params, "width")?;
        let height = optional_u32(&params, "height")?;
        let monitor_id = optional_trimmed_str(&params, "monitor_id")?;
        let opacity = optional_f64(&params, "opacity")?;

        let (app, mut record) = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let app = guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?;
            if app.kind != AppKind::Web {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is not a Web app"
                )));
            }
            let sandbox_dir = root
                .try_sandbox_dir(&app_id)
                .unwrap_or_else(|_| app.sandbox_path.clone());
            let spec = read_manifest_if_present(&sandbox_dir)
                .map(|m| m.effective_widget_spec())
                .unwrap_or_default();
            let mut rec = guard
                .get_widget(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read widget record: {e}")))?
                .unwrap_or_else(|| WidgetRecord::from_spec(&app_id, &spec));
            if let Some(nx) = x {
                rec.x = Some(nx);
            }
            if let Some(ny) = y {
                rec.y = Some(ny);
            }
            if let Some(nw) = width {
                rec.width = nw.max(spec.min_width);
            }
            if let Some(nh) = height {
                rec.height = nh.max(spec.min_height);
            }
            if let Some(mid) = monitor_id {
                rec.monitor_id = Some(mid);
            }
            if let Some(op) = opacity {
                rec.opacity = op.clamp(0.25, 1.0);
            }
            guard
                .upsert_widget(&rec)
                .map_err(|e| RpcError::internal(format!("failed to save widget layout: {e}")))?;
            (app, rec)
        };

        if self.widget_host.is_widget_active(&app_id) {
            let _ = self
                .widget_host
                .update_layout(
                    &app_id,
                    x,
                    y,
                    width.map(|_| record.width),
                    height.map(|_| record.height),
                    opacity.map(|_| record.opacity),
                )
                .await;
        }
        record.opacity = record.opacity.clamp(0.25, 1.0);
        let summary = self.build_widget_summary(&root, &app, Some(&record));
        serde_json::to_value(summary)
            .map_err(|e| RpcError::internal(format!("failed to serialize widget summary: {e}")))
    }

    async fn handle_set_widget_layer(&self, params: Value) -> Result<Value, RpcError> {
        let (root, _, _, registry) = self.snapshot_context().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let layer = parse_widget_layer(required_non_empty_str(&params, "layer")?)?;

        let (app, record) = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let app = guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?;
            if app.kind != AppKind::Web {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is not a Web app"
                )));
            }
            let sandbox_dir = root
                .try_sandbox_dir(&app_id)
                .unwrap_or_else(|_| app.sandbox_path.clone());
            let spec = read_manifest_if_present(&sandbox_dir)
                .map(|m| m.effective_widget_spec())
                .unwrap_or_default();
            let mut rec = guard
                .get_widget(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read widget record: {e}")))?
                .unwrap_or_else(|| WidgetRecord::from_spec(&app_id, &spec));
            rec.layer = layer;
            guard
                .upsert_widget(&rec)
                .map_err(|e| RpcError::internal(format!("failed to save widget layer: {e}")))?;
            (app, rec)
        };

        if self.widget_host.is_widget_active(&app_id) {
            self.widget_host
                .set_layer(&app_id, layer)
                .await
                .map_err(RpcError::internal)?;
        }
        let summary = self.build_widget_summary(&root, &app, Some(&record));
        serde_json::to_value(summary)
            .map_err(|e| RpcError::internal(format!("failed to serialize widget summary: {e}")))
    }

    async fn handle_set_widget_locked(&self, params: Value) -> Result<Value, RpcError> {
        let (root, _, _, registry) = self.snapshot_context().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let locked = optional_bool(&params, "locked")?
            .ok_or_else(|| RpcError::invalid_params("missing boolean field 'locked'"))?;

        let (app, record) = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let app = guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?;
            if app.kind != AppKind::Web {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is not a Web app"
                )));
            }
            let sandbox_dir = root
                .try_sandbox_dir(&app_id)
                .unwrap_or_else(|_| app.sandbox_path.clone());
            let spec = read_manifest_if_present(&sandbox_dir)
                .map(|m| m.effective_widget_spec())
                .unwrap_or_default();
            let mut rec = guard
                .get_widget(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read widget record: {e}")))?
                .unwrap_or_else(|| WidgetRecord::from_spec(&app_id, &spec));
            rec.locked = locked;
            guard
                .upsert_widget(&rec)
                .map_err(|e| RpcError::internal(format!("failed to save widget lock state: {e}")))?;
            (app, rec)
        };

        if self.widget_host.is_widget_active(&app_id) {
            self.widget_host
                .set_locked(&app_id, locked)
                .await
                .map_err(RpcError::internal)?;
        }
        let summary = self.build_widget_summary(&root, &app, Some(&record));
        serde_json::to_value(summary)
            .map_err(|e| RpcError::internal(format!("failed to serialize widget summary: {e}")))
    }

    async fn handle_open_widget_companion(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        self.window_hub.queue_companion_request(&app_id);
        self.touch_activity().await;
        Ok(json!({ "ok": true, "app_id": app_id }))
    }

    fn spawn_widget_auto_restore(self: &Arc<Self>) {
        let handler = Arc::clone(self);
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            let ctx_opt = {
                let state = handler.state.lock().await;
                state.context.as_ref().map(|ctx| {
                    (
                        ctx.root.clone(),
                        ctx.settings.clone(),
                        Arc::clone(&ctx.registry),
                    )
                })
            };
            let Some((root, settings, registry)) = ctx_opt else {
                return;
            };
            let enabled_ids: Vec<String> = {
                let guard = registry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard
                    .list_enabled_widgets()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|w| w.app_id)
                    .collect()
            };
            if enabled_ids.is_empty() {
                return;
            }
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_millis(350)) => {}
            }
            for app_id in enabled_ids {
                if shutdown.is_cancelled() || handler.supervisor.is_shutting_down() {
                    break;
                }
                if let Err(err) = handler
                    .enable_widget_internal(&root, &settings, &registry, &app_id)
                    .await
                {
                    eprintln!(
                        "fictild: failed to auto-restore widget '{app_id}': {}",
                        err.message
                    );
                }
            }
        });
    }

    async fn handle_update_settings(&self, params: Value) -> Result<Value, RpcError> {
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

    async fn handle_get_update_state(&self) -> Result<Value, RpcError> {
        let root = {
            let mut state = self.state.lock().await;
            state.touch_activity();
            state.context.as_ref().map(|ctx| ctx.root.clone())
        };
        let snap = self.updater.snapshot(root.as_ref());
        serde_json::to_value(snap)
            .map_err(|e| RpcError::internal(format!("failed to serialize update state: {e}")))
    }

    async fn handle_check_for_updates(&self, params: Value) -> Result<Value, RpcError> {
        let force = optional_bool(&params, "force")?.unwrap_or(false);
        let (root, settings) = {
            let mut state = self.state.lock().await;
            if self.update_installing.load(Ordering::SeqCst) {
                return Err(RpcError::invalid_request(
                    "an update installation is currently in progress",
                ));
            }
            state.touch_activity();
            match state.context.as_ref() {
                Some(ctx) => (Some(ctx.root.clone()), ctx.settings.clone()),
                None => (None, Settings::default()),
            }
        };
        let snap = self
            .updater
            .check_for_updates(root, settings, force)
            .await
            .map_err(update_err_to_rpc)?;
        self.touch_activity().await;
        serde_json::to_value(snap)
            .map_err(|e| RpcError::internal(format!("failed to serialize update state: {e}")))
    }

    async fn handle_download_update(&self) -> Result<Value, RpcError> {
        let (root, settings) = {
            let mut state = self.state.lock().await;
            if self.update_installing.load(Ordering::SeqCst) {
                return Err(RpcError::invalid_request(
                    "an update installation is currently in progress",
                ));
            }
            state.touch_activity();
            let ctx = require_context(&state)?;
            (ctx.root.clone(), ctx.settings.clone())
        };
        let snap = self
            .updater
            .download_update(root, settings, Arc::clone(&self.disk_saver_gate))
            .await
            .map_err(update_err_to_rpc)?;
        self.touch_activity().await;
        serde_json::to_value(snap)
            .map_err(|e| RpcError::internal(format!("failed to serialize update state: {e}")))
    }

    async fn handle_cancel_update_download(&self) -> Result<Value, RpcError> {
        self.touch_activity().await;
        let snap = self.updater.cancel_download();
        serde_json::to_value(snap)
            .map_err(|e| RpcError::internal(format!("failed to serialize update state: {e}")))
    }

    async fn handle_install_downloaded_update(&self, params: Value) -> Result<Value, RpcError> {
        let allow_stop_running_apps =
            optional_bool(&params, "allowStopRunningApps")?.unwrap_or(false);

        // Hard block #1: Disk Saver exclusive write lock (never bypassable).
        let _ds_read = self.disk_saver_gate.try_read().map_err(|_| {
            RpcError::invalid_request("Disk Saver cleanup is currently running; retry shortly")
        })?;

        let (root, registry, mut install_guard, _host_guard) = {
            let mut state = self.state.lock().await;
            if self.supervisor.is_shutting_down() {
                return Err(RpcError::invalid_request("daemon is shutting down"));
            }
            if self
                .update_installing
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return Err(RpcError::invalid_request(
                    "an update installation is already in progress",
                ));
            }
            let install_guard = InstallGuard {
                flag: &self.update_installing,
                keep_armed: false,
            };
            // Hard blocks #2-#6: active mutating/agent operations (never bypassable).
            if self.has_active_imports() {
                return Err(RpcError::invalid_request(
                    "cannot install update while a source import is active",
                ));
            }
            if self.jobs.has_active_jobs() {
                return Err(RpcError::invalid_request(
                    "cannot install update while an onboarding job is active",
                ));
            }
            if self.companion.has_active_activity() {
                return Err(RpcError::invalid_request(
                    "cannot install update while a Companion turn, rebuild, or maintenance operation is active",
                ));
            }
            if self.studio_assistant.has_active_turn() {
                return Err(RpcError::invalid_request(
                    "cannot install update while a Studio assistant turn is active",
                ));
            }
            if self
                .in_flight_host_ops
                .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return Err(RpcError::invalid_request(
                    "cannot install update while a host operation is active",
                ));
            }
            let guard = InFlightGuard {
                counter: Arc::clone(&self.in_flight_host_ops),
            };
            state.touch_activity();
            let ctx = require_context(&state)?;
            (
                ctx.root.clone(),
                Arc::clone(&ctx.registry),
                install_guard,
                guard,
            )
        };

        let record = self
            .updater
            .ready_download_record(&root)
            .map_err(update_err_to_rpc)?;

        let running_ids = self.supervisor.running_app_ids();
        if !running_ids.is_empty() && !allow_stop_running_apps {
            let names: Vec<String> = {
                let guard = registry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                running_ids
                    .iter()
                    .map(|id| {
                        guard
                            .get_app(id)
                            .ok()
                            .flatten()
                            .map(|r| r.name.trim().to_string())
                            .filter(|n| !n.is_empty())
                            .unwrap_or_else(|| id.clone())
                    })
                    .collect()
            };
            return Err(RpcError::invalid_request(format!(
                "RUNNING_APPS_CONFIRM_REQUIRED:{}:{}",
                names.len(),
                names.join(",")
            )));
        }

        let min_installer_bytes = self.updater.source_config().min_installer_bytes;
        let launch_root = root.clone();
        let launch_record = record.clone();
        let launch_res = tokio::task::spawn_blocking(move || {
            fictil_host::verify_and_launch_installer(
                &launch_root,
                &launch_record,
                min_installer_bytes,
            )
        })
        .await
        .map_err(|e| RpcError::internal(format!("installer launch task failed: {e}")))?;
        let launched_path = match launch_res {
            Ok(path) => path,
            Err(err) => {
                // Do NOT stop any running managed app if verification or CreateProcessW fails.
                // Re-verify on disk so tampered/corrupt installers revert ReadyToInstall -> Available.
                self.updater.reconcile_verified_on_disk(&root).await;
                return Err(RpcError::invalid_request(format!(
                    "failed to verify or launch installer: {err}"
                )));
            }
        };

        // Keep `update_installing` armed across the shutdown flush delay so no second
        // installer launch or mutating host op can sneak in before the daemon exits.
        install_guard.disarm();
        self.complete_update_install_shutdown().await;

        Ok(json!({
            "launched": true,
            "installerPath": launched_path.to_string_lossy(),
        }))
    }

    async fn complete_update_install_shutdown(&self) {
        // Stop running managed apps & widget host WITHOUT cancelling `self.shutdown` synchronously,
        // otherwise IpcServer breaks out of handle_connection before flushing the response.
        self.widget_host.shutdown().await;
        let running_ids = self.supervisor.running_app_ids();
        for id in running_ids {
            let _ = self.supervisor.stop_app(&id).await;
            self.window_hub.remove_control(&id);
        }
        let token = self.shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(SHUTDOWN_FLUSH_DELAY).await;
            token.cancel();
        });
    }

    async fn handle_skip_update_version(&self, params: Value) -> Result<Value, RpcError> {
        let raw_version = match params.get("version") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "field 'version' must be a string or null",
                ));
            }
        };
        let normalized = normalize_skipped_update_version(raw_version)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;

        let root = {
            let mut state = self.state.lock().await;
            if self.update_installing.load(Ordering::SeqCst) {
                return Err(RpcError::invalid_request(
                    "an update installation is currently in progress",
                ));
            }
            state.touch_activity();
            let ctx = require_context_mut(&mut state)?;
            let mut next = ctx.settings.clone();
            next.skipped_update_version = normalized;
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
            let root = ctx.root.clone();
            state.touch_activity();
            root
        };

        let snap = self.updater.snapshot(Some(&root));
        serde_json::to_value(snap)
            .map_err(|e| RpcError::internal(format!("failed to serialize update state: {e}")))
    }

    fn ensure_auto_check_scheduler(self: &Arc<Self>) {
        if self
            .auto_check_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let handler = Arc::clone(self);
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            const INITIAL_DELAY: Duration = Duration::from_secs(8);
            const TICK_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);

            tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(INITIAL_DELAY) => {}
            }

            let mut ticker = tokio::time::interval(TICK_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                let ctx_opt = {
                    let state = handler.state.lock().await;
                    // CRITICAL: never call state.touch_activity() from the background scheduler
                    // so fictild's idle auto-exit timer keeps working when no clients/apps are active.
                    state
                        .context
                        .as_ref()
                        .map(|ctx| (ctx.root.clone(), ctx.settings.clone()))
                };
                let Some((root, settings)) = ctx_opt else {
                    continue;
                };
                if !handler.updater.should_auto_check(&settings) {
                    continue;
                }
                if shutdown.is_cancelled() || handler.supervisor.is_shutting_down() {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    _ = handler.updater.check_for_updates(Some(root), settings, false) => {}
                }
            }
        });
    }

    async fn handle_get_theme_tokens(&self) -> Result<Value, RpcError> {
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

    async fn handle_refresh_wallpaper_theme(&self) -> Result<Value, RpcError> {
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

    async fn handle_get_pill_summary(&self) -> Result<Value, RpcError> {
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
                                    } else if fs::symlink_metadata(sb.join(".fictil").join("icon.png"))
                                        .is_err()
                                    {
                                        let should_check = {
                                            let mut guard = upgrade_checked
                                                .lock()
                                                .unwrap_or_else(|p| p.into_inner());
                                            guard.insert(rec.id.clone())
                                        };
                                        if should_check && is_generated_fallback_icon(&sb, &rec.id) {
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

    async fn handle_set_autostart(&self, params: Value) -> Result<Value, RpcError> {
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

    async fn handle_register_runner_control(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let pid = required_pid(&params, "pid")?;
        let hwnd = optional_usize(&params, "hwnd")?.unwrap_or(0);
        let control_pipe = validate_local_pipe_name(required_non_empty_str(&params, "control_pipe")?)
            .map_err(RpcError::invalid_params)?;
        let mode = parse_window_mode(required_non_empty_str(&params, "mode")?)?;
        self.window_hub
            .register_control(&app_id, pid, hwnd, control_pipe, mode);
        self.touch_activity().await;
        Ok(json!({ "ok": true }))
    }

    async fn handle_unregister_runner_control(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let pid = required_pid(&params, "pid")?;
        self.window_hub.unregister_control(&app_id, pid);
        self.touch_activity().await;
        Ok(json!({ "ok": true }))
    }

    async fn handle_report_runner_event(
        self: &Arc<Self>,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let pid = required_pid(&params, "pid")?;
        let event_val = params
            .get("event")
            .cloned()
            .ok_or_else(|| RpcError::invalid_params("missing required field 'event'"))?;
        let event: RunnerEventPayload = serde_json::from_value(event_val)
            .map_err(|e| RpcError::invalid_params(format!("invalid runner event payload: {e}")))?;

        let ctx_opt = {
            let mut state = self.state.lock().await;
            state.touch_activity();
            state
                .context
                .as_ref()
                .map(|c| (c.root.clone(), Arc::clone(&c.registry)))
        };
        let root_opt = ctx_opt.as_ref().map(|(r, _)| r);
        let redact = |text: &str| match root_opt {
            Some(root) => self.supervisor.redact_text(root, &app_id, text),
            None => redact_byok_token_patterns(text),
        };

        match event {
            RunnerEventPayload::EarTabClicked => {
                self.window_hub.queue_companion_request(&app_id);
            }
            RunnerEventPayload::BrowserError { mut entry } => {
                entry.message = redact(&entry.message);
                entry.source = entry.source.as_deref().map(redact);
                self.window_hub.record_browser_error(&app_id, entry);
            }
            RunnerEventPayload::ElementPicked { mut element } => {
                redact_picked_element(&mut element, &redact);
                self.window_hub.set_picked_element(&app_id, element.clone());
                self.companion.set_picked_element(&app_id, element);
            }
            RunnerEventPayload::BoundsChanged { bounds } => {
                self.window_hub.update_bounds(&app_id, pid, bounds);
            }
            RunnerEventPayload::WindowClosed => {
                self.window_hub.unregister_control(&app_id, pid);
                self.widget_host.mark_widget_closed(&app_id, pid).await;
            }
            RunnerEventPayload::WidgetLayoutChanged {
                x,
                y,
                width,
                height,
                monitor_id,
            } => {
                if let Some((root, registry)) = ctx_opt.as_ref() {
                    let sandbox_dir = root.try_sandbox_dir(&app_id).ok();
                    let spec = sandbox_dir
                        .as_deref()
                        .and_then(read_manifest_if_present)
                        .map(|m| m.effective_widget_spec())
                        .unwrap_or_default();
                    let guard = registry
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if guard.get_app(&app_id).ok().flatten().is_some() {
                        let mut rec = guard
                            .get_widget(&app_id)
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| WidgetRecord::from_spec(&app_id, &spec));
                        rec.x = Some(x);
                        rec.y = Some(y);
                        rec.width = width.max(spec.min_width);
                        rec.height = height.max(spec.min_height);
                        if monitor_id.is_some() {
                            rec.monitor_id = monitor_id;
                        }
                        let _ = guard.upsert_widget(&rec);
                    }
                }
            }
            RunnerEventPayload::WidgetLayerToggled => {
                if let Some((root, registry)) = ctx_opt.as_ref() {
                    let sandbox_dir = root.try_sandbox_dir(&app_id).ok();
                    let spec = sandbox_dir
                        .as_deref()
                        .and_then(read_manifest_if_present)
                        .map(|m| m.effective_widget_spec())
                        .unwrap_or_default();
                    let guard = registry
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if guard.get_app(&app_id).ok().flatten().is_some() {
                        let mut rec = guard
                            .get_widget(&app_id)
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| WidgetRecord::from_spec(&app_id, &spec));
                        rec.layer = match rec.layer {
                            WidgetLayer::Desktop => WidgetLayer::Top,
                            WidgetLayer::Top => WidgetLayer::Desktop,
                        };
                        let _ = guard.upsert_widget(&rec);
                    }
                }
            }
            RunnerEventPayload::WidgetLockToggled => {
                if let Some((root, registry)) = ctx_opt.as_ref() {
                    let sandbox_dir = root.try_sandbox_dir(&app_id).ok();
                    let spec = sandbox_dir
                        .as_deref()
                        .and_then(read_manifest_if_present)
                        .map(|m| m.effective_widget_spec())
                        .unwrap_or_default();
                    let guard = registry
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if guard.get_app(&app_id).ok().flatten().is_some() {
                        let mut rec = guard
                            .get_widget(&app_id)
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| WidgetRecord::from_spec(&app_id, &spec));
                        rec.locked = !rec.locked;
                        let _ = guard.upsert_widget(&rec);
                    }
                }
            }
            RunnerEventPayload::WidgetHideRequested => {
                if let Some((root, registry)) = ctx_opt {
                    let handler = Arc::clone(self);
                    let target_id = app_id.clone();
                    tokio::spawn(async move {
                        let _ = handler
                            .disable_widget_internal(&root, &registry, &target_id)
                            .await;
                    });
                }
            }
        }
        Ok(json!({ "ok": true }))
    }

    async fn handle_poll_companion_requests(&self) -> Result<Value, RpcError> {
        self.touch_activity().await;
        let requests = self.window_hub.poll_companion_requests();
        Ok(json!({ "requests": requests }))
    }

    async fn handle_get_app_window_bounds(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        self.touch_activity().await;
        let fallback_pids = self.supervisor.running_app_pids(&app_id).await;
        let bounds = self
            .window_hub
            .get_window_bounds(&app_id, fallback_pids)
            .await
            .map_err(RpcError::invalid_request)?;
        serde_json::to_value(bounds)
            .map_err(|e| RpcError::internal(format!("failed to serialize window bounds: {e}")))
    }

    async fn handle_capture_app_screenshot(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        self.touch_activity().await;
        let fallback_pids = self.supervisor.running_app_pids(&app_id).await;
        let capture = self
            .window_hub
            .capture_screenshot(&app_id, fallback_pids)
            .await
            .map_err(RpcError::internal)?;
        serde_json::to_value(capture)
            .map_err(|e| RpcError::internal(format!("failed to serialize screenshot: {e}")))
    }

    async fn handle_set_element_pick_mode(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let enabled = optional_bool(&params, "enabled")?
            .ok_or_else(|| RpcError::invalid_params("missing boolean field 'enabled'"))?;
        self.touch_activity().await;
        let supported = self
            .window_hub
            .set_element_pick_mode(&app_id, enabled)
            .await
            .map_err(RpcError::internal)?;
        Ok(json!({
            "ok": true,
            "supported": supported,
        }))
    }

    async fn handle_get_app_browser_errors(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let clear = optional_bool(&params, "clear")?.unwrap_or(false);
        self.touch_activity().await;
        let errors = self.window_hub.get_browser_errors(&app_id, clear);
        Ok(json!({ "errors": errors }))
    }

    async fn handle_open_companion_session(&self, params: Value) -> Result<Value, RpcError> {
        let (root, settings, _, registry, _host_guard) = self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let maint_guard = self
            .companion
            .begin_maintenance(&app_id)
            .map_err(RpcError::invalid_request)?;
        if self.supervisor.is_deleting(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being deleted"
            )));
        }
        if self.companion.is_rebuilding(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is currently closing or rebuilding"
            )));
        }
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let manifest =
            load_and_normalize_manifest(&sandbox_dir, &app_id).map_err(RpcError::invalid_request)?;
        let app_name = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .ok()
                .flatten()
                .map(|r| r.name)
                .unwrap_or_else(|| manifest.name.clone())
        };

        let (serve_mode, upgraded) = self
            .supervisor
            .ensure_dev_mode(&root, &settings, &app_id)
            .await
            .map_err(|err| {
                if err == "manifest start command requires re-approval" {
                    RpcError::invalid_request(err)
                } else {
                    RpcError::internal(self.supervisor.redact_text(&root, &app_id, &err))
                }
            })?;
        if upgraded {
            self.window_hub.reload_page(&app_id).await;
        }
        let browser_errors = self.window_hub.get_browser_errors(&app_id, false);
        let latest_picked = self.window_hub.get_picked_element(&app_id);
        let snapshot = self
            .companion
            .open_session_under_guard(
                &maint_guard,
                &self.supervisor,
                &app_id,
                &app_name,
                manifest.kind,
                serve_mode,
                upgraded,
                browser_errors,
                latest_picked,
            )
            .map_err(RpcError::invalid_request)?;
        self.touch_activity().await;
        serde_json::to_value(snapshot)
            .map_err(|e| RpcError::internal(format!("failed to serialize session: {e}")))
    }

    async fn handle_close_companion_session(&self, params: Value) -> Result<Value, RpcError> {
        let (root, settings, _, _, _host_guard) = self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let Some((plan, _maint_guard)) = self
            .companion
            .begin_close(&app_id)
            .map_err(RpcError::invalid_request)?
        else {
            return Ok(json!({
                "ok": true,
                "rebuild": RebuildOutcome::NotApplicable,
            }));
        };

        if let Some(mut rx) = plan.active_done_rx {
            if tokio::time::timeout(CLOSE_COMPANION_WAIT_TIMEOUT, rx.wait_for(|&d| d))
                .await
                .is_err()
            {
                self.companion.abort_close_rebuilding(&app_id);
                return Err(RpcError::internal(
                    "Companion turn is still cancelling; retry close_companion_session shortly",
                ));
            }
        }

        let rebuild = if plan.should_rebuild {
            match self
                .supervisor
                .rebuild_and_switch_to_static(&root, &settings, &app_id)
                .await
            {
                Ok(outcome) => {
                    if matches!(outcome, RebuildOutcome::SwitchedToStatic { .. }) {
                        self.window_hub.reload_page(&app_id).await;
                    }
                    outcome
                }
                Err(err) => {
                    let scrubbed = self.supervisor.redact_text(&root, &app_id, &err);
                    self.companion.finish_close(&app_id);
                    return Err(RpcError::internal(scrubbed));
                }
            }
        } else {
            RebuildOutcome::NotApplicable
        };

        self.companion.finish_close(&app_id);
        self.touch_activity().await;
        Ok(json!({
            "ok": true,
            "rebuild": rebuild,
        }))
    }

    async fn handle_get_companion_session(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let (root, _, _, registry) = self.snapshot_context().await?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let manifest =
            load_and_normalize_manifest(&sandbox_dir, &app_id).map_err(RpcError::invalid_request)?;
        let app_name = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .ok()
                .flatten()
                .map(|r| r.name)
                .unwrap_or_else(|| manifest.name.clone())
        };
        let serve_mode = self
            .supervisor
            .current_serve_mode(&app_id)
            .unwrap_or(match manifest.kind {
                AppKind::NativeGui | AppKind::Cli => ServeMode::NativeGui,
                AppKind::Web | AppKind::Service => ServeMode::DevServer,
            });
        let browser_errors = self.window_hub.get_browser_errors(&app_id, false);
        let latest_picked = self.window_hub.get_picked_element(&app_id);
        let snapshot = self.companion.get_session(
            &app_id,
            &app_name,
            manifest.kind,
            serve_mode,
            browser_errors,
            latest_picked,
        );
        serde_json::to_value(snapshot)
            .map_err(|e| RpcError::internal(format!("failed to serialize session: {e}")))
    }

    async fn handle_send_companion_message(&self, params: Value) -> Result<Value, RpcError> {
        let (root, settings, runtime_manager, registry, _host_guard) =
            self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        if self.supervisor.is_deleting(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being deleted"
            )));
        }
        if self.companion.is_in_maintenance(&app_id) || self.companion.is_rebuilding(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is currently rebuilding or rolling back"
            )));
        }
        let prompt = required_non_empty_str(&params, "prompt")?.to_string();
        let screenshot_png_base64 = optional_trimmed_str(&params, "screenshot_png_base64")?;
        let include_logs = optional_bool(&params, "include_logs")?.unwrap_or(true);
        let mut picked_element: Option<PickedElementInfo> = match params.get("picked_element") {
            None | Some(Value::Null) => None,
            Some(val) => Some(serde_json::from_value(val.clone()).map_err(|e| {
                RpcError::invalid_params(format!("invalid picked_element: {e}"))
            })?),
        };

        if screenshot_png_base64
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            && !settings.ai.resolve_active().inputs.image
        {
            return Err(RpcError::invalid_request(
                "Active AI model does not accept image inputs; remove the screenshot or enable image input for this model in Settings.",
            ));
        }
        let driver = self
            .supervisor
            .driver()
            .ok_or_else(|| RpcError::invalid_request("fictil_root is not configured"))?;
        let provider = build_optional_provider(&root, &settings).ok_or_else(|| {
            RpcError::invalid_request(
                "AI provider is not configured; set an AI provider and API key in Settings first",
            )
        })?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        let manifest =
            load_and_normalize_manifest(&sandbox_dir, &app_id).map_err(RpcError::invalid_request)?;
        let app_name = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .ok()
                .flatten()
                .map(|r| r.name)
                .unwrap_or_else(|| manifest.name.clone())
        };
        let serve_mode = self
            .supervisor
            .current_serve_mode(&app_id)
            .unwrap_or(match manifest.kind {
                AppKind::NativeGui | AppKind::Cli => ServeMode::NativeGui,
                AppKind::Web | AppKind::Service => ServeMode::DevServer,
            });
        let redact = |text: &str| self.supervisor.redact_text(&root, &app_id, text);
        if let Some(ref mut elem) = picked_element {
            redact_picked_element(elem, &redact);
        }
        let recent_backend_logs = if include_logs {
            self.supervisor
                .get_app_logs(&root, &app_id, Some(80))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let recent_browser_errors: Vec<BrowserErrorEntry> = if include_logs {
            self.window_hub.get_browser_errors(&app_id, false)
        } else {
            Vec::new()
        };
        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let extra_env = self
            .supervisor
            .load_app_extra_env(&root, &settings, &app_id)
            .map_err(|e| RpcError::internal(self.supervisor.redact_text(&root, &app_id, &e)))?;
        let ui_language = match settings.language {
            UiLanguage::ZhCn => "zh-CN".to_string(),
            UiLanguage::En => "en".to_string(),
            UiLanguage::Auto => String::new(),
        };

        let turn_id = self
            .companion
            .start_turn(StartCompanionTurnParams {
                root,
                settings,
                manifest,
                extra_env,
                driver,
                git_exe,
                provider,
                supervisor: Arc::clone(&self.supervisor),
                app_id,
                app_name,
                serve_mode,
                prompt,
                screenshot_png_base64,
                picked_element,
                recent_backend_logs,
                recent_browser_errors,
                ui_language,
            })
            .map_err(RpcError::invalid_request)?;
        drop(_host_guard);

        self.touch_activity().await;
        Ok(json!({ "turn_id": turn_id }))
    }

    async fn handle_respond_companion_approval(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let approval_id = required_non_empty_str(&params, "approval_id")?;
        let decision_val = params
            .get("decision")
            .cloned()
            .ok_or_else(|| RpcError::invalid_params("missing required field 'decision'"))?;
        let decision: ApprovalDecision = serde_json::from_value(decision_val)
            .map_err(|e| RpcError::invalid_params(format!("invalid approval decision: {e}")))?;
        self.companion
            .respond_approval(&app_id, approval_id, decision)
            .map_err(RpcError::invalid_request)?;
        self.touch_activity().await;
        Ok(json!({ "ok": true }))
    }

    async fn handle_cancel_companion_turn(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        self.companion
            .cancel_turn(&app_id)
            .map_err(RpcError::invalid_request)?;
        self.touch_activity().await;
        Ok(json!({ "ok": true }))
    }

    async fn handle_get_studio_assistant_session(&self) -> Result<Value, RpcError> {
        self.touch_activity().await;
        let snapshot = self.studio_assistant.snapshot();
        serde_json::to_value(snapshot).map_err(|e| {
            RpcError::internal(format!("failed to serialize studio assistant session: {e}"))
        })
    }

    async fn handle_send_studio_assistant_message(
        self: &Arc<Self>,
        params: Value,
    ) -> Result<Value, RpcError> {
        let prompt = required_non_empty_str(&params, "prompt")?.to_string();
        let focused_app_id = optional_trimmed_str(&params, "focused_app_id")?
            .map(|raw| validate_and_normalize_app_id(&raw))
            .transpose()?;
        let attach_diagnostics = optional_bool(&params, "attach_diagnostics")?.unwrap_or(false);
        let ui_language_override = optional_trimmed_str(&params, "ui_language")?;

        if self.studio_assistant.has_active_turn() {
            return Err(RpcError::invalid_request(
                "a Studio assistant turn is already running or cancelling",
            ));
        }

        // Hold `in_flight_host_ops` and the Disk Saver read gate across diagnostics
        // gathering and `start_turn` so shutdown / `set_fictil_root` / idle-exit cannot race in.
        let (root, settings, runtime_manager, registry, _host_guard) =
            self.begin_host_op().await?;
        let driver = self
            .supervisor
            .driver()
            .ok_or_else(|| RpcError::invalid_request("fictil_root is not configured"))?;

        let resolved = settings.ai.resolve_active();
        let api_key = if resolved.protocol.is_local_cli() {
            String::new()
        } else {
            SecretStore::get_secret(&root.secrets_path(), &resolved.secret_key_name)
                .map_err(|e| RpcError::internal(format!("failed to read AI API key: {e}")))?
                .unwrap_or_default()
        };
        let provider = build_provider_for_target(&resolved, api_key, settings.inherit_system_proxy)
            .map_err(|err| {
                RpcError::invalid_request(format!(
                    "AI provider is not configured; set an AI provider and API key in Settings first ({err})"
                ))
            })?;

        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let ui_language = ui_language_override.unwrap_or_else(|| match settings.language {
            UiLanguage::ZhCn => "zh-CN".to_string(),
            UiLanguage::En => "en".to_string(),
            UiLanguage::Auto => String::new(),
        });

        let host = Arc::new(DaemonHostActions {
            handler: Arc::clone(self),
        });
        let (focused_app_name, focused_app_diagnostics) = match focused_app_id.as_deref() {
            Some(app_id) => {
                let app_name = {
                    let guard = registry
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.get_app(app_id).ok().flatten().map(|r| r.name)
                };
                let diagnostics = if attach_diagnostics {
                    host.get_app_diagnostics(app_id, 80).await.ok()
                } else {
                    None
                };
                (app_name, diagnostics)
            }
            None => (None, None),
        };

        let redactor = build_global_redactor(&root);
        let snapshot = self
            .studio_assistant
            .start_turn(StartStudioTurnParams {
                settings,
                driver,
                git_exe,
                provider,
                host,
                redactor,
                prompt,
                focused_app_id,
                focused_app_name,
                focused_app_diagnostics,
                ui_language,
            })
            .map_err(RpcError::invalid_request)?;
        drop(_host_guard);

        self.touch_activity().await;
        serde_json::to_value(snapshot).map_err(|e| {
            RpcError::internal(format!("failed to serialize studio assistant session: {e}"))
        })
    }

    async fn handle_respond_studio_assistant_approval(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let approval_id = required_non_empty_str(&params, "approval_id")?;
        let decision_val = params
            .get("decision")
            .cloned()
            .ok_or_else(|| RpcError::invalid_params("missing required field 'decision'"))?;
        let decision: ApprovalDecision = serde_json::from_value(decision_val)
            .map_err(|e| RpcError::invalid_params(format!("invalid approval decision: {e}")))?;
        self.studio_assistant
            .respond_approval(approval_id, decision)
            .map_err(RpcError::invalid_request)?;
        self.touch_activity().await;
        Ok(json!({ "ok": true }))
    }

    async fn handle_cancel_studio_assistant_turn(&self) -> Result<Value, RpcError> {
        self.touch_activity().await;
        let snapshot = self.studio_assistant.cancel_turn();
        serde_json::to_value(snapshot).map_err(|e| {
            RpcError::internal(format!("failed to serialize studio assistant session: {e}"))
        })
    }

    async fn handle_reset_studio_assistant_session(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let focused_app_id = optional_trimmed_str(&params, "focused_app_id")?
            .map(|raw| validate_and_normalize_app_id(&raw))
            .transpose()?;
        let snapshot = self
            .studio_assistant
            .reset_and_wait(focused_app_id, RESET_STUDIO_ASSISTANT_WAIT_TIMEOUT)
            .await
            .map_err(RpcError::internal)?;
        self.touch_activity().await;
        serde_json::to_value(snapshot).map_err(|e| {
            RpcError::internal(format!("failed to serialize studio assistant session: {e}"))
        })
    }

    async fn handle_trigger_app_rebuild(&self, params: Value) -> Result<Value, RpcError> {
        let (root, settings, _, _, _host_guard) = self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let _maint_guard = self
            .companion
            .begin_maintenance(&app_id)
            .map_err(RpcError::invalid_request)?;
        if self.supervisor.is_deleting(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being deleted"
            )));
        }
        if self.companion.is_rebuilding(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is already rebuilding"
            )));
        }
        let outcome = self
            .supervisor
            .rebuild_and_switch_to_static(&root, &settings, &app_id)
            .await
            .map_err(|err| RpcError::internal(self.supervisor.redact_text(&root, &app_id, &err)))?;
        match &outcome {
            RebuildOutcome::SwitchedToStatic { .. } => {
                self.companion.set_serve_mode(&app_id, ServeMode::StaticDist);
                self.companion.set_rebuild_warning(&app_id, None);
                self.window_hub.reload_page(&app_id).await;
            }
            RebuildOutcome::FallbackToDev { error } => {
                self.companion.set_rebuild_warning(&app_id, Some(error.clone()));
            }
            RebuildOutcome::NotApplicable => {}
        }
        self.touch_activity().await;
        serde_json::to_value(outcome)
            .map_err(|e| RpcError::internal(format!("failed to serialize rebuild outcome: {e}")))
    }

    async fn handle_list_app_snapshots(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let (root, _, runtime_manager, _) = self.snapshot_context().await?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        if !sandbox_dir.join(".fictil").join("history.git").exists() {
            return Ok(json!({ "snapshots": [] }));
        }
        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let snapshots = tokio::task::spawn_blocking(move || {
            SnapshotEngine::new(sandbox_dir, git_exe).list_snapshots()
        })
        .await
        .map_err(|e| RpcError::internal(format!("list snapshots task failed: {e}")))?
        .map_err(|e| RpcError::internal(format!("failed to list snapshots: {e}")))?;
        Ok(json!({ "snapshots": snapshots }))
    }

    async fn handle_rollback_app_snapshot(&self, params: Value) -> Result<Value, RpcError> {
        let (root, settings, runtime_manager, registry, _host_guard) =
            self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let target_rev = required_non_empty_str(&params, "target_rev")?.to_string();
        let restore_data = optional_bool(&params, "restore_data")?.unwrap_or(false);
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let manifest =
            load_and_normalize_manifest(&sandbox_dir, &app_id).map_err(RpcError::invalid_request)?;
        let app_state = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get_app(&app_id).ok().flatten().map(|r| r.state)
        };
        if app_state == Some(AppState::Uninstalling) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being uninstalled"
            )));
        }

        // Block concurrent Companion open/send/close/delete calls across rollback Steps 1-5.
        let _maintenance_guard = self
            .companion
            .begin_maintenance(&app_id)
            .map_err(RpcError::invalid_request)?;
        if self.supervisor.is_deleting(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being deleted"
            )));
        }

        // Step 1: cancel active Companion turn, wait, capture running/window state & uncommitted AI paths.
        if !self
            .companion
            .cancel_and_wait(&app_id, ROLLBACK_COMPANION_WAIT_TIMEOUT)
            .await
        {
            return Err(RpcError::internal(
                "Companion turn is still cancelling; retry rollback shortly",
            ));
        }
        let running_snapshot = self.supervisor.app_state_snapshot(&app_id);
        let was_widget = self.widget_host.is_widget_active(&app_id);
        let was_running = running_snapshot.is_some() || was_widget;
        let was_window_open = running_snapshot.is_some_and(|(_, win)| win);
        let uncommitted_paths = self.companion.get_uncommitted_paths(&app_id);

        // Step 2: detach widget if active, then stop the app to release all file, SQLite, and WebView2 handles.
        if was_widget {
            let _ = self.widget_host.remove_widget(&app_id).await;
        }
        self.supervisor
            .stop_app(&app_id)
            .await
            .map_err(RpcError::internal)?;
        self.window_hub.remove_control(&app_id);

        // Step 3: run safe rollback inside spawn_blocking, then diff from `safety_rev`
        // (which captured any uncommitted dirty edits, e.g. dirty package.json) to `target_rev`.
        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let rb_sandbox = sandbox_dir.clone();
        let rb_manifest = manifest.clone();
        let rb_target = target_rev.clone();
        let rb_uncommitted = uncommitted_paths.clone();
        let (report, mut changed_files) = tokio::task::spawn_blocking(move || {
            let engine = SnapshotEngine::new(rb_sandbox, git_exe);
            let report = engine.rollback(&rb_target, &rb_manifest, restore_data, &rb_uncommitted)?;
            let changed = match report.safety_rev.as_deref() {
                Some(safety_rev) => engine.changed_files_between(safety_rev, &report.target_rev)?,
                None => Vec::new(),
            };
            Ok::<_, fictil_snapshot::SnapshotError>((report, changed))
        })
        .await
        .map_err(|e| RpcError::internal(format!("rollback task failed: {e}")))?
        .map_err(|e| {
            RpcError::internal(
                self.supervisor
                    .redact_text(&root, &app_id, &format!("rollback failed: {e}")),
            )
        })?;

        for path in &uncommitted_paths {
            changed_files.push(path.to_string_lossy().replace('\\', "/"));
        }

        // Step 3 succeeded, so those uncommitted paths have been processed and reverted.
        self.companion.clear_uncommitted_paths(&app_id);

        // Step 4: sync dependencies if dependency manifests changed.
        let mut deps_synced = false;
        if touches_dependency_manifest(&changed_files) && !manifest.setup.is_empty() {
            self.supervisor
                .run_setup_commands(&root, &settings, &app_id, &manifest)
                .await
                .map_err(|err| {
                    RpcError::internal(self.supervisor.redact_text(&root, &app_id, &err))
                })?;
            deps_synced = true;
        }

        // Step 5: if app was running before rollback, relaunch (refreshing static build if Installed).
        let mut relaunched = false;
        let mut rebuild_warning = None;
        if was_running {
            let force_dev = if app_state == Some(AppState::Installed)
                && manifest.kind == AppKind::Web
                && manifest.build.is_some()
            {
                match self
                    .supervisor
                    .run_static_build(&root, &settings, &app_id, &manifest)
                    .await
                    .map_err(|err| {
                        RpcError::internal(self.supervisor.redact_text(&root, &app_id, &err))
                    })? {
                    Ok(_) => false,
                    Err(warn) => {
                        rebuild_warning = Some(warn);
                        true
                    }
                }
            } else {
                false
            };
            let launched = self
                .supervisor
                .launch_app(
                    &root,
                    &settings,
                    &app_id,
                    app_state,
                    was_window_open && !was_widget,
                    force_dev,
                    &self.window_hub,
                )
                .await
                .map_err(|err| {
                    RpcError::internal(self.supervisor.redact_text(&root, &app_id, &err))
                })?;
            if was_widget {
                let _ = self
                    .enable_widget_internal(&root, &settings, &registry, &app_id)
                    .await;
            }
            self.companion.set_serve_mode(&app_id, launched.serve_mode);
            self.companion
                .set_rebuild_warning(&app_id, rebuild_warning.clone());
            relaunched = true;
        }

        self.touch_activity().await;
        // Step 6: return full rollback outcome.
        let result = RollbackAppResult {
            report,
            deps_synced,
            relaunched,
            rebuild_warning,
        };
        serde_json::to_value(result)
            .map_err(|e| RpcError::internal(format!("failed to serialize rollback result: {e}")))
    }

    async fn handle_get_app_logs(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let tail = optional_usize(&params, "tail")?;
        let (root, _, _, _) = self.snapshot_context().await?;
        let lines = self
            .supervisor
            .get_app_logs(&root, &app_id, tail)
            .map_err(RpcError::internal)?;
        Ok(json!({ "lines": lines }))
    }

    async fn handle_get_app_secret_status(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let (root, settings, _, _) = self.snapshot_context().await?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let secrets_path = root
            .try_app_secrets_path(&app_id)
            .map_err(|e| RpcError::internal(e.to_string()))?;
        let configured_keys = SecretStore::list_keys(&secrets_path)
            .map_err(|e| RpcError::internal(format!("failed to list app secrets: {e}")))?;
        let byok_proxy_enabled = self.supervisor.is_byok_enabled(&root, &app_id);
        let byok_supported = !settings.ai.providers.is_empty()
            && settings.ai.resolve_active().protocol == AiProviderKind::OpenAiCompatible;

        let manifest_opt = read_manifest_if_present(&sandbox_dir);
        let trust_manifest_secrets = manifest_opt.as_ref().is_some_and(|m| {
            matches!(m.source.source_type.as_str(), "recipe" | "template")
        });
        let mut required: Vec<SecretRequirement> = manifest_opt
            .map(|m| m.required_secrets)
            .unwrap_or_default();
        let workspace_dir = sandbox_dir.join("workspace");
        if !trust_manifest_secrets && workspace_dir.is_dir() {
            if let Ok(Ok(report)) = tokio::task::spawn_blocking(move || scan_workspace(&workspace_dir)).await {
                let mut seen: HashSet<String> = required.iter().map(|r| r.env.clone()).collect();
                for req in report.detected_secrets {
                    if seen.insert(req.env.clone()) {
                        required.push(req);
                    }
                }
            }
        }

        Ok(json!({
            "configured_keys": configured_keys,
            "byok_proxy_enabled": byok_proxy_enabled,
            "byok_supported": byok_supported,
            "required": required,
        }))
    }

    async fn handle_revoke_byok_proxy(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let (root, _, _, _) = self.snapshot_context().await?;
        self.supervisor.revoke_byok_proxy(&root, &app_id);
        Ok(json!({ "ok": true }))
    }

    async fn handle_fetch_provider_models(&self, params: Value) -> Result<Value, RpcError> {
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

    async fn handle_detect_local_clis(&self, params: Value) -> Result<Value, RpcError> {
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

    async fn handle_install_app(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let create_desktop_shortcut =
            optional_bool(&params, "create_desktop_shortcut")?.unwrap_or(true);
        let create_start_menu_shortcut =
            optional_bool(&params, "create_start_menu_shortcut")?.unwrap_or(true);
        let custom_icon_rel = optional_trimmed_str(&params, "custom_icon_rel")?;

        let (root, settings, runtime_manager, registry, _host_guard) =
            self.begin_host_op().await?;
        let _maint_guard = self
            .companion
            .begin_maintenance(&app_id)
            .map_err(RpcError::invalid_request)?;
        if self.supervisor.is_deleting(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being deleted"
            )));
        }
        if self.companion.is_rebuilding(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is currently rebuilding"
            )));
        }

        let app_record = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?
        };
        match app_record.state {
            AppState::Importing => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is still importing"
                )));
            }
            AppState::Uninstalling => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is being uninstalled"
                )));
            }
            AppState::Draft | AppState::Installed => {}
        }

        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        let is_real_sandbox = fs::symlink_metadata(&sandbox_dir)
            .map(|m| m.is_dir() && !is_reparse_or_symlink(&m))
            .unwrap_or(false);
        if !is_real_sandbox {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let manifest =
            load_and_normalize_manifest(&sandbox_dir, &app_id).map_err(RpcError::invalid_request)?;

        let want_shortcuts = create_desktop_shortcut || create_start_menu_shortcut;
        let launcher_exe = if want_shortcuts {
            Some(resolve_launcher_exe()?)
        } else {
            None
        };
        let shortcut_roots = if want_shortcuts || !app_record.shortcut_paths.is_empty() {
            Some(self.resolve_shortcut_roots().await?)
        } else {
            None
        };

        let mut static_built = false;
        let mut built_dist_dir = None;
        if manifest.kind == AppKind::Web && manifest.build.is_some() {
            match self
                .supervisor
                .run_static_build(&root, &settings, &app_id, &manifest)
                .await
            {
                Ok(Ok(dist_dir)) => {
                    static_built = true;
                    built_dist_dir = Some(dist_dir);
                }
                Ok(Err(build_err)) => {
                    let scrubbed = self.supervisor.redact_text(&root, &app_id, &build_err);
                    return Err(RpcError::invalid_request(format!(
                        "static build failed: {scrubbed}"
                    )));
                }
                Err(err) => {
                    let scrubbed = self.supervisor.redact_text(&root, &app_id, &err);
                    return Err(RpcError::internal(format!(
                        "static build failed: {scrubbed}"
                    )));
                }
            }
        }

        let display_name = if app_record.name.trim().is_empty() {
            manifest.name.clone()
        } else {
            app_record.name.clone()
        };

        let icon_sandbox = sandbox_dir.clone();
        let icon_app_id = app_id.clone();
        let icon_name = display_name.clone();
        let icon_rel = custom_icon_rel.clone();
        let icon_result = tokio::task::spawn_blocking(move || {
            ensure_app_icon(&icon_sandbox, &icon_app_id, &icon_name, icon_rel.as_deref())
        })
        .await
        .map_err(|e| RpcError::internal(format!("icon task failed: {e}")))?
        .map_err(|e| RpcError::invalid_request(format!("failed to prepare app icon: {e}")))?;

        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let snap_sandbox = sandbox_dir.clone();
        let snap_manifest = manifest.clone();
        let tag_created = tokio::task::spawn_blocking(move || {
            let engine = SnapshotEngine::new(snap_sandbox, git_exe);
            engine.init_or_sync(&snap_manifest)?;
            engine.commit_if_dirty("Install milestone v1", &snap_manifest)?;
            engine.ensure_milestone_tag("v1")
        })
        .await
        .map_err(|e| RpcError::internal(format!("snapshot milestone task failed: {e}")))?
        .map_err(|e| {
            RpcError::internal(
                self.supervisor
                    .redact_text(&root, &app_id, &format!("failed to tag milestone v1: {e}")),
            )
        })?;

        // Serialize cross-app shortcut creation + registry commit across shared Desktop/Start Menu dirs.
        let _shortcut_guard = self.shortcut_lock.lock().await;
        let created_paths: Vec<PathBuf> = if want_shortcuts {
            let req = ShortcutRequest {
                app_id: app_id.clone(),
                app_name: display_name.clone(),
                launcher_exe: launcher_exe.expect("resolved above when want_shortcuts is true"),
                icon_path: icon_result.icon_path.clone(),
                options: ShortcutOptions {
                    create_desktop: create_desktop_shortcut,
                    create_start_menu: create_start_menu_shortcut,
                },
            };
            let roots_for_create = shortcut_roots
                .clone()
                .expect("resolved above when want_shortcuts is true");
            tokio::task::spawn_blocking(move || create_app_shortcuts(&req, &roots_for_create))
                .await
                .map_err(|e| RpcError::internal(format!("create shortcuts task failed: {e}")))?
                .map_err(|e| RpcError::internal(format!("failed to create shortcuts: {e}")))?
        } else {
            Vec::new()
        };

        let old_paths: Vec<PathBuf> = app_record
            .shortcut_paths
            .iter()
            .map(PathBuf::from)
            .collect();
        let new_paths_str: Vec<String> = created_paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let updated_record = AppRecord {
            id: app_record.id.clone(),
            sync_id: app_record.sync_id.clone(),
            name: display_name,
            state: AppState::Installed,
            kind: manifest.kind,
            sandbox_path: sandbox_dir.clone(),
            shortcut_paths: new_paths_str.clone(),
            installed_tag: Some("v1".to_string()),
            created_at: app_record.created_at.clone(),
            updated_at: current_utc_rfc3339(),
        };

        commit_shortcut_registry_update(
            &registry,
            &updated_record,
            &old_paths,
            &created_paths,
            shortcut_roots.as_ref(),
            "failed to persist installed app record",
        )
        .await?;
        drop(_shortcut_guard);

        if let Some(dist_dir) = built_dist_dir {
            if !self.companion.has_session(&app_id)
                && self.supervisor.current_serve_mode(&app_id) == Some(ServeMode::DevServer)
            {
                match self
                    .supervisor
                    .switch_running_to_static_dir(&app_id, dist_dir)
                    .await
                {
                    Ok(true) => {
                        self.window_hub.reload_page(&app_id).await;
                    }
                    Ok(false) => {}
                    Err(err) => {
                        eprintln!(
                            "fictild: failed to switch '{app_id}' from dev_server to static_dist: {}",
                            self.supervisor.redact_text(&root, &app_id, &err)
                        );
                    }
                }
            }
        }

        self.touch_activity().await;
        let result = InstallAppResult {
            app: updated_record,
            installed_tag: "v1".to_string(),
            tag_created,
            icon_path: icon_result.icon_path.to_string_lossy().into_owned(),
            icon_source: icon_result.source,
            shortcut_paths: new_paths_str,
            static_built,
        };
        serde_json::to_value(result)
            .map_err(|e| RpcError::internal(format!("failed to serialize install result: {e}")))
    }

    async fn handle_update_app_shortcuts(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let create_desktop_shortcut = optional_bool(&params, "create_desktop_shortcut")?
            .ok_or_else(|| RpcError::invalid_params("missing boolean field 'create_desktop_shortcut'"))?;
        let create_start_menu_shortcut = optional_bool(&params, "create_start_menu_shortcut")?
            .ok_or_else(|| {
                RpcError::invalid_params("missing boolean field 'create_start_menu_shortcut'")
            })?;

        let (root, _, _, registry, _host_guard) = self.begin_host_op().await?;
        let _maint_guard = self
            .companion
            .begin_maintenance(&app_id)
            .map_err(RpcError::invalid_request)?;
        if self.supervisor.is_deleting(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being deleted"
            )));
        }

        let app_record = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?
        };
        match app_record.state {
            AppState::Uninstalling => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is being uninstalled"
                )));
            }
            AppState::Importing => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is still importing"
                )));
            }
            AppState::Draft => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' must be installed before updating shortcuts"
                )));
            }
            AppState::Installed => {}
        }

        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        let want_shortcuts = create_desktop_shortcut || create_start_menu_shortcut;
        let old_paths: Vec<PathBuf> = app_record
            .shortcut_paths
            .iter()
            .map(PathBuf::from)
            .collect();
        let shortcut_roots = if want_shortcuts || !old_paths.is_empty() {
            Some(self.resolve_shortcut_roots().await?)
        } else {
            None
        };

        let prepared_shortcut_req = if want_shortcuts {
            let is_real_sandbox = fs::symlink_metadata(&sandbox_dir)
                .map(|m| m.is_dir() && !is_reparse_or_symlink(&m))
                .unwrap_or(false);
            if !is_real_sandbox {
                return Err(RpcError::invalid_request(format!(
                    "sandbox not found for app '{app_id}'"
                )));
            }
            let launcher_exe = resolve_launcher_exe()?;
            let existing_icon = sandbox_dir.join(".fictil").join("icon.ico");
            let icon_path = if is_safe_file_within(&sandbox_dir, &existing_icon) {
                existing_icon
            } else {
                let icon_sandbox = sandbox_dir.clone();
                let icon_app_id = app_id.clone();
                let icon_name = app_record.name.clone();
                tokio::task::spawn_blocking(move || {
                    ensure_app_icon(&icon_sandbox, &icon_app_id, &icon_name, None)
                })
                .await
                .map_err(|e| RpcError::internal(format!("icon task failed: {e}")))?
                .map_err(|e| RpcError::internal(format!("failed to prepare app icon: {e}")))?
                .icon_path
            };
            Some(ShortcutRequest {
                app_id: app_id.clone(),
                app_name: app_record.name.clone(),
                launcher_exe,
                icon_path,
                options: ShortcutOptions {
                    create_desktop: create_desktop_shortcut,
                    create_start_menu: create_start_menu_shortcut,
                },
            })
        } else {
            None
        };

        // Serialize cross-app shortcut creation + registry commit across shared Desktop/Start Menu dirs.
        let _shortcut_guard = self.shortcut_lock.lock().await;
        let created_paths: Vec<PathBuf> = if let Some(req) = prepared_shortcut_req {
            let roots_for_create = shortcut_roots
                .clone()
                .expect("resolved above when want_shortcuts is true");
            tokio::task::spawn_blocking(move || create_app_shortcuts(&req, &roots_for_create))
                .await
                .map_err(|e| RpcError::internal(format!("update shortcuts task failed: {e}")))?
                .map_err(|e| RpcError::internal(format!("failed to update shortcuts: {e}")))?
        } else {
            Vec::new()
        };

        let new_paths_str: Vec<String> = created_paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let mut updated_record = app_record.clone();
        updated_record.shortcut_paths = new_paths_str.clone();
        updated_record.updated_at = current_utc_rfc3339();

        let removed_shortcuts = commit_shortcut_registry_update(
            &registry,
            &updated_record,
            &old_paths,
            &created_paths,
            shortcut_roots.as_ref(),
            "failed to persist updated shortcuts",
        )
        .await?;
        drop(_shortcut_guard);

        self.touch_activity().await;
        let result = UpdateShortcutsResult {
            app: updated_record,
            shortcut_paths: new_paths_str,
            removed_shortcuts,
        };
        serde_json::to_value(result)
            .map_err(|e| RpcError::internal(format!("failed to serialize shortcut result: {e}")))
    }

    async fn handle_uninstall_app(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let result = self.teardown_and_uninstall_app(app_id, true).await?;
        serde_json::to_value(result)
            .map_err(|e| RpcError::internal(format!("failed to serialize uninstall result: {e}")))
    }

    async fn handle_get_storage_usage(&self) -> Result<Value, RpcError> {
        let (root, _, _, _, _host_guard) = self.begin_host_op().await?;
        let breakdown = tokio::task::spawn_blocking(move || inspect_storage_usage(&root))
            .await
            .map_err(|e| RpcError::internal(format!("storage inspection task failed: {e}")))?
            .map_err(|e| RpcError::internal(format!("failed to inspect storage usage: {e}")))?;
        self.touch_activity().await;
        serde_json::to_value(breakdown)
            .map_err(|e| RpcError::internal(format!("failed to serialize storage usage: {e}")))
    }

    async fn handle_run_disk_saver(&self) -> Result<Value, RpcError> {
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

    async fn teardown_and_uninstall_app(
        &self,
        app_id: String,
        cancel_studio_assistant: bool,
    ) -> Result<UninstallAppResult, RpcError> {
        let (root, _, _, registry, _host_guard) = self.begin_host_op().await?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;

        // Mark deleting and cancel any in-flight launch FIRST so racing opens/sends/launches
        // are rejected while active onboarding jobs, Companion turns, and external Studio assistant ops cancel.
        let _delete_guard = self.supervisor.begin_delete(&app_id);

        // Cancel active onboarding jobs and Companion turns first so nothing writes to <sandbox> during deletion.
        if !self
            .jobs
            .cancel_for_app_and_wait(&app_id, DELETE_JOB_WAIT_TIMEOUT)
            .await
        {
            return Err(RpcError::internal(
                "onboarding job is still cancelling; retry uninstall_app shortly",
            ));
        }
        if !self
            .companion
            .cancel_and_wait(&app_id, DELETE_COMPANION_WAIT_TIMEOUT)
            .await
        {
            return Err(RpcError::internal(
                "Companion turn is still cancelling; retry uninstall_app shortly",
            ));
        }
        // Only cancel/wait on Studio assistant for external uninstall/delete requests;
        // skipping when invoked from `DaemonHostActions::uninstall_app` avoids self-deadlock.
        if cancel_studio_assistant
            && !self
                .studio_assistant
                .cancel_and_wait(DELETE_COMPANION_WAIT_TIMEOUT)
                .await
        {
            return Err(RpcError::internal(
                "Studio assistant turn is still cancelling; retry uninstall_app shortly",
            ));
        }

        let _maintenance_guard = self
            .companion
            .begin_maintenance(&app_id)
            .map_err(|err| {
                RpcError::invalid_request(format!("{err}; retry uninstall_app shortly"))
            })?;

        let launch_lock = self.supervisor.app_launch_lock(&app_id);
        let _launch_guard = launch_lock.lock().await;

        // Persist `Uninstalling` BEFORE destructive teardown so a crash mid-uninstall
        // leaves the app blocked from launching/installing and cleanly recoverable.
        let stored_shortcut_paths: Vec<PathBuf> = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(mut rec) = guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
            {
                let paths = rec.shortcut_paths.iter().map(PathBuf::from).collect();
                if rec.state != AppState::Uninstalling {
                    rec.state = AppState::Uninstalling;
                    rec.updated_at = current_utc_rfc3339();
                    guard.upsert_app(&rec).map_err(|e| {
                        RpcError::internal(format!("failed to mark app uninstalling: {e}"))
                    })?;
                }
                paths
            } else {
                Vec::new()
            }
        };

        // Purge per-origin storage from shared widget-host WebView2 before tearing down
        // the app backend/sandbox so deleted apps never leave cookies/localStorage/IndexedDB behind.
        self.widget_host
            .purge_origin_and_remove(&app_id, &GatewayServer::app_origin(&app_id))
            .await;
        self.supervisor
            .stop_app_locked(&app_id)
            .await
            .map_err(RpcError::internal)?;
        self.companion.remove_session(&app_id);
        self.window_hub.clear_app(&app_id);
        self.supervisor.revoke_byok_proxy(&root, &app_id);
        self.supervisor.clear_app_data(&app_id);

        let removed_shortcuts: Vec<String> = if !stored_shortcut_paths.is_empty() {
            let shortcut_roots = self.resolve_shortcut_roots().await?;
            let _shortcut_guard = self.shortcut_lock.lock().await;
            tokio::task::spawn_blocking(move || {
                remove_shortcuts(&stored_shortcut_paths, &shortcut_roots)
            })
            .await
            .map_err(|e| RpcError::internal(format!("remove shortcuts task failed: {e}")))?
            .map_err(|e| RpcError::internal(format!("failed to remove shortcuts: {e}")))?
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
        } else {
            Vec::new()
        };

        let reclaimed_bytes = match fs::symlink_metadata(&sandbox_dir) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
            Err(err) => {
                return Err(RpcError::internal(format!(
                    "failed to inspect sandbox directory {}: {err}",
                    sandbox_dir.display()
                )));
            }
            Ok(_) => {
                let dir_to_remove = sandbox_dir.clone();
                tokio::task::spawn_blocking(move || {
                    let bytes = dir_size_no_follow(&dir_to_remove);
                    remove_dir_all_with_retry(&dir_to_remove)?;
                    Ok::<u64, std::io::Error>(bytes)
                })
                .await
                .map_err(|e| RpcError::internal(format!("delete cleanup task failed: {e}")))?
                .map_err(|e| {
                    RpcError::internal(format!(
                        "failed to remove sandbox directory {}: {e}",
                        sandbox_dir.display()
                    ))
                })?
            }
        };

        let remaining_widgets_empty = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .delete_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to delete app record: {e}")))?;
            guard
                .list_widgets()
                .map(|rows| rows.is_empty())
                .unwrap_or(false)
        };
        if remaining_widgets_empty && !self.widget_host.has_active_widgets() {
            let widget_wv2_dir = root.widget_host_webview2_dir();
            if widget_wv2_dir.exists() {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = remove_dir_all_with_retry(&widget_wv2_dir);
                })
                .await;
            }
        }
        {
            let mut state = self.state.lock().await;
            state.running_apps.remove(&app_id);
            state.touch_activity();
        }

        Ok(UninstallAppResult {
            ok: true,
            app_id,
            removed_shortcuts,
            reclaimed_bytes,
        })
    }

    async fn handle_delete_app(&self, params: Value) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        self.teardown_and_uninstall_app(app_id, true).await?;
        Ok(json!({ "ok": true }))
    }

    async fn handle_ensure_runtime(&self, params: Value) -> Result<Value, RpcError> {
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

    fn handle_locked(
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
                        FictilRoot::save_bootstrap(bootstrap_path, ctx.root.root()).map_err(|e| {
                            RpcError::internal(format!("failed to persist bootstrap.json: {e}"))
                        })?;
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
                let snapshot = self
                    .jobs
                    .get_job(job_id)
                    .ok_or_else(|| RpcError::invalid_request(format!("onboarding job not found: {job_id}")))?;
                serde_json::to_value(snapshot)
                    .map_err(|e| RpcError::internal(format!("failed to serialize job: {e}")))
            }
            "respond_approval" => {
                let job_id = required_non_empty_str(&params, "job_id")?;
                let approval_id = required_non_empty_str(&params, "approval_id")?;
                let decision_val = params.get("decision").cloned().ok_or_else(|| {
                    RpcError::invalid_params("missing required field 'decision'")
                })?;
                let decision: ApprovalDecision = serde_json::from_value(decision_val).map_err(|e| {
                    RpcError::invalid_params(format!("invalid approval decision: {e}"))
                })?;
                self.jobs
                    .respond_approval(job_id, approval_id, decision)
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

struct DaemonRpcAdapter(Arc<DaemonHandler>);

#[async_trait]
impl RpcHandler for DaemonRpcAdapter {
    async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.0.dispatch(method, params).await
    }
}

struct DaemonHostActions {
    handler: Arc<DaemonHandler>,
}

#[async_trait]
impl StudioHostActions for DaemonHostActions {
    async fn list_apps(&self) -> Result<Value, AgentError> {
        let (root, _, _, registry) = self
            .handler
            .snapshot_context()
            .await
            .map_err(rpc_err_to_agent_err)?;
        let running_set: HashSet<String> = {
            let state = self.handler.state.lock().await;
            let mut set: HashSet<String> = state.running_apps.keys().cloned().collect();
            set.extend(self.handler.supervisor.running_app_ids());
            set
        };
        let apps = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .list_apps()
                .map_err(|e| AgentError::ToolExecution(format!("failed to list apps: {e}")))?
        };
        let mut entries = Vec::with_capacity(apps.len());
        for app in apps {
            let running = running_set.contains(&app.id);
            let latest_job = self.handler.jobs.latest_job_for_app(&app.id).map(|job| {
                let redacted_error = job.error.as_deref().map(|err| {
                    let app_redactor = self.handler.supervisor.build_redactor_for_app(&root, &app.id);
                    redact_byok_token_patterns(&app_redactor.redact(err))
                });
                json!({
                    "job_id": job.job_id,
                    "phase": job.phase,
                    "error": redacted_error,
                })
            });
            entries.push(json!({
                "id": app.id,
                "name": app.name,
                "state": app.state,
                "kind": app.kind,
                "running": running,
                "installed_tag": app.installed_tag,
                "latest_onboarding_job": latest_job,
                "created_at": app.created_at,
                "updated_at": app.updated_at,
            }));
        }
        Ok(json!({ "apps": entries }))
    }

    async fn get_app_diagnostics(&self, app_id: &str, log_lines: usize) -> Result<Value, AgentError> {
        let app_id = validate_and_normalize_app_id(app_id).map_err(rpc_err_to_agent_err)?;
        let (root, _, _, registry) = self
            .handler
            .snapshot_context()
            .await
            .map_err(rpc_err_to_agent_err)?;
        let app = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .map_err(|e| AgentError::ToolExecution(format!("failed to read registry: {e}")))?
                .ok_or_else(|| AgentError::ToolExecution(format!("app '{app_id}' not found")))?
        };
        let state_running = {
            let state = self.handler.state.lock().await;
            state.running_apps.contains_key(&app_id)
        };
        let running = state_running || self.handler.supervisor.app_state_snapshot(&app_id).is_some();
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| AgentError::ToolExecution(e.to_string()))?;
        let manifest = read_manifest_if_present(&sandbox_dir);
        let log_limit = log_lines.clamp(1, 120);
        let app_logs_tail = self
            .handler
            .supervisor
            .get_app_logs(&root, &app_id, Some(log_limit))
            .unwrap_or_default();
        let latest_onboarding_job = self.handler.jobs.latest_job_for_app(&app_id).map(|mut job| {
            let keep_from = job.logs.len().saturating_sub(log_limit);
            if keep_from > 0 {
                job.logs.drain(..keep_from);
            }
            job
        });
        let compatibility_scan = if app.state == AppState::Importing {
            let workspace_dir = sandbox_dir.join("workspace");
            if workspace_dir.is_dir() {
                tokio::task::spawn_blocking(move || scan_workspace(&workspace_dir))
                    .await
                    .ok()
                    .and_then(Result::ok)
            } else {
                None
            }
        } else {
            None
        };

        let mut payload = json!({
            "app": app,
            "running": running,
            "manifest": manifest,
            "latest_onboarding_job": latest_onboarding_job,
            "app_logs_tail": app_logs_tail,
            "compatibility_scan": compatibility_scan,
        });
        let app_redactor = self.handler.supervisor.build_redactor_for_app(&root, &app_id);
        let redact = |s: &str| redact_byok_token_patterns(&app_redactor.redact(s));
        redact_json_strings(&mut payload, &redact);
        Ok(payload)
    }

    async fn get_environment_status(&self) -> Result<Value, AgentError> {
        let (root, settings, runtime_manager, _) = self
            .handler
            .snapshot_context()
            .await
            .map_err(rpc_err_to_agent_err)?;
        let daemon_status = {
            let mut state = self.handler.state.lock().await;
            state.prune_dead_pids();
            let managed = self.handler.supervisor.running_app_ids();
            state.snapshot_status(self.handler.gateway.port(), self.handler.gateway.pac_url(), managed)
        };
        let runtimes = runtime_manager.status_all();
        let storage_root = root.clone();
        let storage = tokio::task::spawn_blocking(move || inspect_storage_usage(&storage_root))
            .await
            .ok()
            .and_then(Result::ok);
        Ok(json!({
            "daemon": daemon_status,
            "runtimes": runtimes,
            "settings": {
                "mirrorPreset": settings.mirror_preset,
                "inheritSystemProxy": settings.inherit_system_proxy,
                "downloadDir": settings.download_dir,
                "language": settings.language,
                "themeMode": settings.theme_mode,
            },
            "storage": storage,
        }))
    }

    async fn list_curated_recipes(&self) -> Result<Value, AgentError> {
        Ok(json!({ "recipes": list_curated_recipes() }))
    }

    async fn import_app(&self, req: StudioImportAppRequest) -> Result<StudioStartedJobRef, AgentError> {
        let mut params = serde_json::Map::new();
        params.insert("source_type".into(), Value::String(req.source_type));
        if let Some(url) = req.url {
            params.insert("url".into(), Value::String(url));
        }
        if let Some(path) = req.path {
            params.insert("path".into(), Value::String(path));
        }
        if let Some(recipe_id) = req.recipe_id {
            params.insert("recipe_id".into(), Value::String(recipe_id));
        }
        if let Some(name) = req.name {
            params.insert("name".into(), Value::String(name));
        }
        let res = self
            .handler
            .handle_import_source(Value::Object(params))
            .await
            .map_err(rpc_err_to_agent_err)?;
        extract_started_job_ref(&res)
    }

    async fn retry_app_onboarding(&self, app_id: &str) -> Result<StudioStartedJobRef, AgentError> {
        let res = self
            .handler
            .handle_retry_onboarding(json!({ "app_id": app_id }))
            .await
            .map_err(rpc_err_to_agent_err)?;
        extract_started_job_ref(&res)
    }

    async fn launch_app(&self, app_id: &str) -> Result<Value, AgentError> {
        self.handler
            .handle_launch_app(json!({ "app_id": app_id }))
            .await
            .map_err(rpc_err_to_agent_err)
    }

    async fn stop_app(&self, app_id: &str) -> Result<Value, AgentError> {
        self.handler
            .handle_stop_app(json!({ "app_id": app_id }))
            .await
            .map_err(rpc_err_to_agent_err)
    }

    async fn rebuild_app(&self, app_id: &str) -> Result<Value, AgentError> {
        self.handler
            .handle_trigger_app_rebuild(json!({ "app_id": app_id }))
            .await
            .map_err(rpc_err_to_agent_err)
    }

    async fn install_runtime(&self, kind: &str) -> Result<Value, AgentError> {
        self.handler
            .handle_ensure_runtime(json!({ "kind": kind }))
            .await
            .map_err(rpc_err_to_agent_err)
    }

    async fn update_network_settings(
        &self,
        mirror_preset: Option<String>,
        inherit_system_proxy: Option<bool>,
    ) -> Result<Value, AgentError> {
        let mut patch = serde_json::Map::new();
        if let Some(preset) = mirror_preset {
            patch.insert("mirrorPreset".into(), Value::String(preset));
        }
        if let Some(inherit) = inherit_system_proxy {
            patch.insert("inheritSystemProxy".into(), Value::Bool(inherit));
        }
        if patch.is_empty() {
            return Err(AgentError::ToolExecution(
                "provide at least one of 'mirror_preset' or 'inherit_system_proxy'".into(),
            ));
        }
        let updated = self
            .handler
            .handle_update_settings(Value::Object(patch))
            .await
            .map_err(rpc_err_to_agent_err)?;
        Ok(json!({
            "mirrorPreset": updated["mirrorPreset"],
            "inheritSystemProxy": updated["inheritSystemProxy"],
        }))
    }

    async fn uninstall_app(&self, app_id: &str) -> Result<Value, AgentError> {
        let app_id = validate_and_normalize_app_id(app_id).map_err(rpc_err_to_agent_err)?;
        let result = self
            .handler
            .teardown_and_uninstall_app(app_id, false)
            .await
            .map_err(rpc_err_to_agent_err)?;
        serde_json::to_value(result).map_err(|e| {
            AgentError::ToolExecution(format!("failed to serialize uninstall result: {e}"))
        })
    }

    async fn resolve_app_sandbox(
        &self,
        app_id: &str,
        for_write_or_exec: bool,
    ) -> Result<StudioAppSandboxTarget, AgentError> {
        let app_id = validate_and_normalize_app_id(app_id).map_err(rpc_err_to_agent_err)?;
        let (root, _, _, registry) = self
            .handler
            .snapshot_context()
            .await
            .map_err(rpc_err_to_agent_err)?;
        let app = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .map_err(|e| AgentError::ToolExecution(format!("failed to read registry: {e}")))?
                .ok_or_else(|| AgentError::ToolExecution(format!("app '{app_id}' not found")))?
        };
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| AgentError::ToolExecution(e.to_string()))?;
        let is_real_sandbox = fs::symlink_metadata(&sandbox_dir)
            .map(|m| m.is_dir() && !is_reparse_or_symlink(&m))
            .unwrap_or(false);
        if !is_real_sandbox {
            return Err(AgentError::ToolExecution(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }

        if for_write_or_exec {
            if app.state == AppState::Uninstalling || self.handler.supervisor.is_deleting(&app_id) {
                return Err(AgentError::ToolExecution(format!(
                    "app '{app_id}' is currently uninstalling; write/exec is blocked"
                )));
            }
            let state_running = {
                let mut state = self.handler.state.lock().await;
                state.prune_dead_pids();
                state.running_apps.contains_key(&app_id)
            };
            if state_running || self.handler.supervisor.app_state_snapshot(&app_id).is_some() {
                return Err(AgentError::ToolExecution(format!(
                    "app '{app_id}' is currently running; call stop_app before modifying files or running commands"
                )));
            }
            if self.handler.jobs.has_active_job_for_app(&app_id) {
                return Err(AgentError::ToolExecution(format!(
                    "app '{app_id}' has an active onboarding job; wait for it to finish before modifying files or running commands"
                )));
            }
            if self.handler.companion.has_active_turn_for_app(&app_id) {
                return Err(AgentError::ToolExecution(format!(
                    "app '{app_id}' has an active Companion turn or maintenance operation; wait for it to finish before modifying files or running commands"
                )));
            }
        }

        let manifest = load_and_normalize_manifest(&sandbox_dir, &app_id)
            .unwrap_or_else(|_| placeholder_manifest(&app));
        let redactor = self.handler.supervisor.build_redactor_for_app(&root, &app_id);

        Ok(StudioAppSandboxTarget {
            app_id: app.id,
            app_name: app.name,
            app_state: app.state,
            sandbox_dir,
            manifest,
            extra_env: HashMap::new(),
            redactor,
        })
    }
}

impl DaemonHandler {
    async fn dispatch(self: &Arc<Self>, method: &str, params: Value) -> Result<Value, RpcError> {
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
            "send_studio_assistant_message" => self.handle_send_studio_assistant_message(params).await,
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
    let widget_host = WidgetHostManager::new(
        config.pipe_name.clone(),
        gateway.pac_url().to_string(),
    );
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
        .serve(Arc::new(DaemonRpcAdapter(Arc::clone(&handler))), shutdown.clone())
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
        Ok(None) => Ok(None),
        Err(err) => {
            eprintln!(
                "warning: starting unconfigured; failed to read bootstrap {}: {err}",
                bp.display()
            );
            Ok(None)
        }
    }
}

fn build_global_redactor(root: &FictilRoot) -> SecretRedactor {
    let mut secrets = Vec::new();
    if let Ok(global_map) = SecretStore::load_all(&root.secrets_path()) {
        secrets.extend(global_map.into_values());
    }
    SecretRedactor::new(secrets)
}

fn redact_json_strings(value: &mut Value, redact: &dyn Fn(&str) -> String) {
    match value {
        Value::String(s) => {
            *s = redact(s);
        }
        Value::Array(items) => {
            for item in items {
                redact_json_strings(item, redact);
            }
        }
        Value::Object(map) => {
            for val in map.values_mut() {
                redact_json_strings(val, redact);
            }
        }
        _ => {}
    }
}

fn update_err_to_rpc(err: UpdateCoordinatorError) -> RpcError {
    RpcError::invalid_request(err.into_message())
}

fn rpc_err_to_agent_err(err: RpcError) -> AgentError {
    AgentError::ToolExecution(err.message)
}

fn extract_started_job_ref(val: &Value) -> Result<StudioStartedJobRef, AgentError> {
    let app_id = val
        .get("app_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| AgentError::ToolExecution("missing app_id in job start response".into()))?;
    let job_id = val
        .get("job_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| AgentError::ToolExecution("missing job_id in job start response".into()))?;
    Ok(StudioStartedJobRef { app_id, job_id })
}

fn placeholder_manifest(app: &AppRecord) -> FictilManifest {
    let mut manifest = FictilManifest::sample_web(&app.id, &app.name);
    manifest.kind = app.kind;
    manifest.runtimes = Default::default();
    manifest.required_secrets.clear();
    manifest.setup.clear();
    manifest.build = None;
    manifest.start = ManifestCommand {
        cmd: "node".into(),
        args: Vec::new(),
        cwd: Some(".".into()),
        env: BTreeMap::new(),
    };
    manifest.readiness = match app.kind {
        AppKind::Web | AppKind::Service => ReadinessSpec::Http {
            url: "http://127.0.0.1:{{PORT}}/".into(),
            timeout_sec: 15,
        },
        AppKind::NativeGui | AppKind::Cli => ReadinessSpec::Window { timeout_sec: 15 },
    };
    manifest.window = WindowSpec {
        width: 960,
        height: 640,
        title: app.name.clone(),
    };
    manifest.userdata_paths.clear();
    manifest.source = SourceMeta {
        source_type: "local".into(),
        url: None,
        imported_at: app.created_at.clone(),
    };
    manifest
}

fn build_optional_provider(root: &FictilRoot, settings: &Settings) -> Option<Arc<dyn LlmProvider>> {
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

fn host_git_available() -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        dir.join("git.exe").is_file()
            || dir.join("git.cmd").is_file()
            || dir.join("git").is_file()
    })
}

fn parse_import_source(params: &Value) -> Result<ImportSource, RpcError> {
    let source_type = required_non_empty_str(params, "source_type")?;
    match source_type {
        "git" => {
            let url = required_non_empty_str(params, "url")?;
            Ok(ImportSource::GitUrl {
                url: url.to_string(),
            })
        }
        "local_dir" => {
            let path = required_non_empty_str(params, "path")?;
            Ok(ImportSource::LocalDir {
                path: PathBuf::from(path),
            })
        }
        "zip" => {
            let path = required_non_empty_str(params, "path")?;
            Ok(ImportSource::ZipFile {
                path: PathBuf::from(path),
            })
        }
        "template" => {
            let template_id = required_non_empty_str(params, "template_id")?;
            Ok(ImportSource::Template {
                template_id: template_id.to_string(),
            })
        }
        "recipe" => {
            let recipe_id = required_non_empty_str(params, "recipe_id")?;
            Ok(ImportSource::Recipe {
                recipe_id: recipe_id.to_string(),
            })
        }
        other => Err(RpcError::invalid_params(format!(
            "unsupported source_type '{other}'; expected 'git', 'local_dir', 'zip', 'template', or 'recipe'"
        ))),
    }
}

fn parse_window_mode(raw: &str) -> Result<WindowMode, RpcError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "web" => Ok(WindowMode::Web),
        "overlay" => Ok(WindowMode::Overlay),
        "widget" => Ok(WindowMode::Widget),
        other => Err(RpcError::invalid_params(format!(
            "unsupported window mode '{other}'; expected 'web', 'overlay', or 'widget'"
        ))),
    }
}

fn parse_widget_layer(raw: &str) -> Result<WidgetLayer, RpcError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "desktop" => Ok(WidgetLayer::Desktop),
        "top" => Ok(WidgetLayer::Top),
        other => Err(RpcError::invalid_params(format!(
            "unsupported widget layer '{other}'; expected 'desktop' or 'top'"
        ))),
    }
}

fn redact_picked_element(element: &mut PickedElementInfo, redact: &dyn Fn(&str) -> String) {
    element.selector = redact(&element.selector);
    element.text = redact(&element.text);
    element.page_url = element.page_url.as_deref().map(redact);
    for val in element.computed_style.values_mut() {
        *val = redact(val);
    }
}

fn parse_runtime_kind(raw: &str) -> Result<RuntimeKind, RpcError> {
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

fn remove_reparse_point_only(path: &Path, meta: &fs::Metadata) -> std::io::Result<()> {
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

fn remove_dir_all_with_retry(dir: &Path) -> std::io::Result<()> {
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

async fn rollback_new_shortcuts(
    newly_created: Vec<PathBuf>,
    shortcut_roots: Option<&ShortcutRoots>,
) {
    if newly_created.is_empty() {
        return;
    }
    if let Some(roots) = shortcut_roots.cloned() {
        let _ = tokio::task::spawn_blocking(move || remove_shortcuts(&newly_created, &roots)).await;
    }
}

async fn commit_shortcut_registry_update(
    registry: &Arc<StdMutex<RegistryDb>>,
    updated_record: &AppRecord,
    old_paths: &[PathBuf],
    created_paths: &[PathBuf],
    shortcut_roots: Option<&ShortcutRoots>,
    persist_err_label: &str,
) -> Result<Vec<String>, RpcError> {
    let stale_paths = diff_paths_not_in(old_paths, created_paths);
    let newly_created = diff_paths_not_in(created_paths, old_paths);

    // Remove stale shortcuts BEFORE committing registry.db so a removal failure
    // rolls back newly created shortcuts and leaves registry.db tracking all surviving links.
    let removed_shortcuts: Vec<String> = if !stale_paths.is_empty() {
        if let Some(roots_for_cleanup) = shortcut_roots.cloned() {
            let remove_res = tokio::task::spawn_blocking(move || {
                remove_shortcuts(&stale_paths, &roots_for_cleanup)
            })
            .await
            .map_err(|e| RpcError::internal(format!("remove shortcuts task failed: {e}")));
            match remove_res {
                Ok(Ok(removed)) => removed
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
                Ok(Err(err)) => {
                    rollback_new_shortcuts(newly_created, shortcut_roots).await;
                    return Err(RpcError::internal(format!(
                        "failed to remove stale shortcuts: {err}"
                    )));
                }
                Err(rpc_err) => {
                    rollback_new_shortcuts(newly_created, shortcut_roots).await;
                    return Err(rpc_err);
                }
            }
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let upsert_res = {
        let guard = registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.upsert_app(updated_record)
    };
    if let Err(err) = upsert_res {
        rollback_new_shortcuts(newly_created, shortcut_roots).await;
        return Err(RpcError::internal(format!("{persist_err_label}: {err}")));
    }

    Ok(removed_shortcuts)
}

fn make_on_ready_callback(registry: Arc<StdMutex<RegistryDb>>) -> OnReadyCallback {
    Arc::new(move |job_root: &FictilRoot, manifest: &FictilManifest| {
        let now = current_utc_rfc3339();
        let sandbox_path = job_root
            .try_sandbox_dir(&manifest.id)
            .unwrap_or_else(|_| job_root.sandboxes_dir().join(&manifest.id));
        if !has_any_fictil_icon_file(&sandbox_path) {
            let _ = ensure_app_icon(&sandbox_path, &manifest.id, &manifest.name, None);
        }
        let guard = registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let created_at = guard
            .get_app(&manifest.id)
            .ok()
            .flatten()
            .map(|r| r.created_at)
            .unwrap_or_else(|| now.clone());
        let record = AppRecord {
            id: manifest.id.clone(),
            sync_id: None,
            name: manifest.name.clone(),
            state: AppState::Draft,
            kind: manifest.kind,
            sandbox_path,
            shortcut_paths: vec![],
            installed_tag: None,
            created_at,
            updated_at: now,
        };
        let _ = guard.upsert_app(&record);
    })
}

async fn wait_for_counter_to_drain(counter: &AtomicUsize, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while counter.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn resolve_launcher_exe() -> Result<PathBuf, RpcError> {
    let exe = std::env::current_exe()
        .map_err(|e| RpcError::internal(format!("failed to locate fictild executable: {e}")))?
        .with_file_name("fictil-launcher.exe");
    if !exe.is_file() {
        return Err(RpcError::internal(format!(
            "fictil-launcher.exe not found next to fictild ({})",
            exe.display()
        )));
    }
    Ok(exe)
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

fn has_any_fictil_icon_file(sandbox_dir: &Path) -> bool {
    let fictil_dir = sandbox_dir.join(".fictil");
    fs::symlink_metadata(fictil_dir.join("icon.png")).is_ok()
        || fs::symlink_metadata(fictil_dir.join("icon.ico")).is_ok()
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

fn normalize_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('/', "\\");
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw
    };
    stripped.to_lowercase()
}

fn diff_paths_not_in(candidates: &[PathBuf], keep: &[PathBuf]) -> Vec<PathBuf> {
    let keep_keys: HashSet<String> = keep.iter().map(|p| normalize_path_key(p)).collect();
    candidates
        .iter()
        .filter(|p| !keep_keys.contains(&normalize_path_key(p)))
        .cloned()
        .collect()
}

fn dir_size_no_follow(root: &Path) -> u64 {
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

fn read_manifest_if_present(sandbox_dir: &Path) -> Option<FictilManifest> {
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

fn clear_readonly_recursive(dir: &Path) {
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

fn settings_file_path(root: &FictilRoot) -> PathBuf {
    root.config_dir().join("settings.json")
}

fn require_context(state: &DaemonState) -> Result<&FictilContext, RpcError> {
    state
        .context
        .as_ref()
        .ok_or_else(|| RpcError::invalid_request("fictil_root is not configured"))
}

fn require_context_mut(state: &mut DaemonState) -> Result<&mut FictilContext, RpcError> {
    state
        .context
        .as_mut()
        .ok_or_else(|| RpcError::invalid_request("fictil_root is not configured"))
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

fn optional_trimmed_str(params: &Value, field: &str) -> Result<Option<String>, RpcError> {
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

fn optional_trimmed_str_alias(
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

fn optional_bool(params: &Value, field: &str) -> Result<Option<bool>, RpcError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(RpcError::invalid_params(format!(
            "field '{field}' must be a boolean"
        ))),
    }
}

fn optional_usize(params: &Value, field: &str) -> Result<Option<usize>, RpcError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| RpcError::invalid_params(format!("field '{field}' must be a non-negative integer"))),
        Some(_) => Err(RpcError::invalid_params(format!(
            "field '{field}' must be a non-negative integer"
        ))),
    }
}

fn optional_i32(params: &Value, field: &str) -> Result<Option<i32>, RpcError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| RpcError::invalid_params(format!("field '{field}' must be a 32-bit integer"))),
        Some(_) => Err(RpcError::invalid_params(format!(
            "field '{field}' must be a 32-bit integer"
        ))),
    }
}

fn optional_u32(params: &Value, field: &str) -> Result<Option<u32>, RpcError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| RpcError::invalid_params(format!("field '{field}' must be a non-negative integer"))),
        Some(_) => Err(RpcError::invalid_params(format!(
            "field '{field}' must be a non-negative integer"
        ))),
    }
}

fn optional_f64(params: &Value, field: &str) -> Result<Option<f64>, RpcError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_f64()
            .filter(|v| v.is_finite())
            .map(Some)
            .ok_or_else(|| RpcError::invalid_params(format!("field '{field}' must be a finite number"))),
        Some(_) => Err(RpcError::invalid_params(format!(
            "field '{field}' must be a finite number"
        ))),
    }
}

fn parse_string_map(params: &Value, field: &str) -> Result<HashMap<String, String>, RpcError> {
    let Some(val) = params.get(field) else {
        return Ok(HashMap::new());
    };
    if val.is_null() {
        return Ok(HashMap::new());
    }
    let obj = val
        .as_object()
        .ok_or_else(|| RpcError::invalid_params(format!("field '{field}' must be a JSON object")))?;
    let mut map = HashMap::with_capacity(obj.len());
    for (k, v) in obj {
        let s = v.as_str().ok_or_else(|| {
            RpcError::invalid_params(format!("value for '{field}.{k}' must be a string"))
        })?;
        map.insert(k.clone(), s.to_string());
    }
    Ok(map)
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
    fictil_core::validate_app_id(&normalized)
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
        assert!(parse_import_source(&json!({ "source_type": "recipe", "recipe_id": "  " })).is_err());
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
        assert!(err.message.contains("onboarding"), "unexpected error: {err}");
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
        assert!(err.message.contains("Companion"), "unexpected error: {err}");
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
        assert!(err.message.contains("Companion"), "unexpected error: {err}");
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
            ("register_running_app", json!({ "app_id": "demo", "pid": 1234 })),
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
        assert!(err.message.contains("shutting down"), "unexpected error: {err}");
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
        assert!(err.message.contains("shutting down"), "unexpected error: {err}");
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
        assert!(err.message.contains("Studio assistant"), "unexpected: {err}");
        handler.studio_assistant.set_active_turn_for_test(false);

        // 7. Concurrent / duplicate install_downloaded_update is rejected atomically.
        handler.update_installing.store(true, Ordering::SeqCst);
        let err = handler
            .dispatch("install_downloaded_update", allow_params)
            .await
            .unwrap_err();
        assert_eq!(err.code, -32600);
        assert!(err.message.contains("already in progress"), "unexpected: {err}");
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
        tokio::time::timeout(
            Duration::from_secs(1),
            handler.shutdown.cancelled(),
        )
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
        fs::write(web_sb.join("workspace").join("dist").join("index.html"), "<h1>Note</h1>")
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
        assert!(native_err.message.contains("native GUI"), "unexpected: {native_err}");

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
}
