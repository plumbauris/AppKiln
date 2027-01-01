use fictil_core::{FictilRoot, WidgetLayer};
use fictil_ipc::{IpcClient, IpcError};
use fictil_window::{
    RunnerNetworkPolicy, WallpaperThemeTokens, WidgetHostRunnerConfig, WindowBoundsSnapshot,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

const HOST_READY_TIMEOUT: Duration = Duration::from_secs(10);
const HOST_READY_POLL: Duration = Duration::from_millis(60);
const HOST_PING_TIMEOUT: Duration = Duration::from_millis(1500);
const HOST_RPC_TIMEOUT: Duration = Duration::from_secs(10);
const HOST_SHUTDOWN_WAIT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug)]
pub struct AddWidgetRequest {
    pub app_id: String,
    pub title: String,
    pub url: String,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: u32,
    pub height: u32,
    pub min_width: u32,
    pub min_height: u32,
    pub transparent: bool,
    pub layer: WidgetLayer,
    pub locked: bool,
    pub opacity: f64,
    pub theme_tokens: Option<Value>,
    pub network_policy: Option<RunnerNetworkPolicy>,
}

#[derive(Clone, Debug)]
pub struct AddedWidgetInfo {
    pub pid: u32,
    pub hwnd: usize,
    pub control_pipe: String,
    pub bounds: Option<WindowBoundsSnapshot>,
}

#[cfg(windows)]
struct OwnedJobHandle(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
// SAFETY: Win32 Job Object HANDLE is safe to send/share across threads under Mutex synchronization.
unsafe impl Send for OwnedJobHandle {}
#[cfg(windows)]
unsafe impl Sync for OwnedJobHandle {}

#[cfg(windows)]
impl Drop for OwnedJobHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn create_kill_on_close_job(raw_process_handle: std::os::windows::io::RawHandle) -> Option<OwnedJobHandle> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    unsafe {
        let job = CreateJobObjectW(None, None).ok()?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .is_err()
        {
            let _ = CloseHandle(job);
            return None;
        }
        if AssignProcessToJobObject(job, HANDLE(raw_process_handle)).is_err() {
            let _ = CloseHandle(job);
            return None;
        }
        Some(OwnedJobHandle(job))
    }
}

struct WidgetHostProcess {
    pid: u32,
    control_pipe: String,
    child: Child,
    #[cfg(windows)]
    _job: Option<OwnedJobHandle>,
    active_widgets: HashMap<String, usize>,
}

#[derive(Default)]
struct WidgetHostInner {
    process: Option<WidgetHostProcess>,
    shutting_down: bool,
}

#[derive(Clone)]
pub struct WidgetHostManager {
    daemon_pipe: String,
    pac_url: String,
    inner: Arc<AsyncMutex<WidgetHostInner>>,
    active_snapshot: Arc<StdMutex<HashSet<String>>>,
}

impl WidgetHostManager {
    pub fn new(daemon_pipe: String, pac_url: String) -> Self {
        Self {
            daemon_pipe,
            pac_url,
            inner: Arc::new(AsyncMutex::new(WidgetHostInner::default())),
            active_snapshot: Arc::new(StdMutex::new(HashSet::new())),
        }
    }

    pub fn has_active_widgets(&self) -> bool {
        !self
            .active_snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }

    pub fn is_widget_active(&self, app_id: &str) -> bool {
        self.active_snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(app_id)
    }

    pub fn active_widget_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .active_snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect();
        ids.sort();
        ids
    }

    fn sync_snapshot(&self, active: &HashMap<String, usize>) {
        let mut snap = self
            .active_snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snap.clear();
        snap.extend(active.keys().cloned());
    }

    fn clear_snapshot(&self) {
        self.active_snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    async fn ensure_started(
        &self,
        inner: &mut WidgetHostInner,
        root: &FictilRoot,
    ) -> Result<(u32, String), String> {
        if inner.shutting_down {
            return Err("daemon is shutting down".into());
        }

        if let Some(proc_ref) = inner.process.as_mut() {
            let still_running = matches!(proc_ref.child.try_wait(), Ok(None));
            if still_running {
                let pipe = proc_ref.control_pipe.clone();
                if rpc_call_with_timeout(&pipe, "ping", json!({}), HOST_PING_TIMEOUT)
                    .await
                    .is_ok()
                {
                    return Ok((proc_ref.pid, pipe));
                }
            }
            // Existing widget-host exited or became unresponsive; tear down cleanly before respawn.
            if let Some(stale) = inner.process.take() {
                terminate_host_process(stale).await;
                self.clear_snapshot();
            }
        }

        let runner_exe = resolve_runner_exe()?;
        let user_data_dir = root.widget_host_webview2_dir();
        fs::create_dir_all(&user_data_dir)
            .map_err(|e| format!("failed to create widget-host webview2 dir: {e}"))?;

        let control_pipe = format!(r"\\.\pipe\fictil-widget-host-{}", Uuid::new_v4());
        let config = WidgetHostRunnerConfig {
            daemon_pipe: Some(self.daemon_pipe.clone()),
            control_pipe: control_pipe.clone(),
            pac_url: self.pac_url.clone(),
            user_data_dir,
        };
        config
            .validate()
            .map_err(|e| format!("invalid widget-host config: {e}"))?;

        let mut cmd = Command::new(&runner_exe);
        cmd.args(config.to_cli_args())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn widget-host runner: {e}"))?;
        let pid = child
            .id()
            .ok_or_else(|| "spawned widget-host exited immediately".to_string())?;

        #[cfg(windows)]
        let job = child.raw_handle().and_then(create_kill_on_close_job);

        let deadline = Instant::now() + HOST_READY_TIMEOUT;
        let mut ready = false;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!(
                    "widget-host exited prematurely during startup ({status})"
                ));
            }
            if rpc_call_with_timeout(&control_pipe, "ping", json!({}), HOST_PING_TIMEOUT)
                .await
                .is_ok()
            {
                ready = true;
                break;
            }
            tokio::time::sleep(HOST_READY_POLL).await;
        }

        if !ready {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(format!(
                "widget-host did not become ready on '{control_pipe}' within {}s",
                HOST_READY_TIMEOUT.as_secs()
            ));
        }

        inner.process = Some(WidgetHostProcess {
            pid,
            control_pipe: control_pipe.clone(),
            child,
            #[cfg(windows)]
            _job: job,
            active_widgets: HashMap::new(),
        });
        Ok((pid, control_pipe))
    }

    pub async fn add_widget(
        &self,
        root: &FictilRoot,
        req: AddWidgetRequest,
    ) -> Result<AddedWidgetInfo, String> {
        let mut inner = self.inner.lock().await;
        let (pid, control_pipe) = self.ensure_started(&mut inner, root).await?;

        let params = json!({
            "app_id": req.app_id,
            "title": req.title,
            "url": req.url,
            "x": req.x,
            "y": req.y,
            "width": req.width,
            "height": req.height,
            "min_width": req.min_width,
            "min_height": req.min_height,
            "transparent": req.transparent,
            "layer": req.layer,
            "locked": req.locked,
            "opacity": req.opacity,
            "theme_tokens": req.theme_tokens,
            "network_policy": req.network_policy,
        });

        let reply = match rpc_call_with_timeout(&control_pipe, "add_widget", params, HOST_RPC_TIMEOUT).await {
            Ok(val) => val,
            Err(err) => {
                // If no widgets were active, tear down the newly spawned host so zero idle memory lingers.
                let should_stop = inner
                    .process
                    .as_ref()
                    .is_some_and(|p| p.active_widgets.is_empty());
                if should_stop {
                    if let Some(proc_item) = inner.process.take() {
                        shutdown_host_process(proc_item).await;
                        self.clear_snapshot();
                    }
                }
                return Err(err);
            }
        };

        let hwnd = reply
            .get("hwnd")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        let bounds = reply
            .get("bounds")
            .cloned()
            .and_then(|v| serde_json::from_value::<WindowBoundsSnapshot>(v).ok());

        if let Some(proc_ref) = inner.process.as_mut() {
            proc_ref.active_widgets.insert(req.app_id, hwnd);
            self.sync_snapshot(&proc_ref.active_widgets);
        }

        Ok(AddedWidgetInfo {
            pid,
            hwnd,
            control_pipe,
            bounds,
        })
    }

    pub async fn remove_widget(&self, app_id: &str) -> Result<bool, String> {
        let mut inner = self.inner.lock().await;
        let Some(proc_ref) = inner.process.as_mut() else {
            return Ok(false);
        };
        let control_pipe = proc_ref.control_pipe.clone();
        let was_tracked = proc_ref.active_widgets.remove(app_id).is_some();
        self.sync_snapshot(&proc_ref.active_widgets);

        if was_tracked {
            let _ = rpc_call_with_timeout(
                &control_pipe,
                "remove_widget",
                json!({ "app_id": app_id }),
                HOST_RPC_TIMEOUT,
            )
            .await;
        }

        if proc_ref.active_widgets.is_empty() {
            if let Some(proc_item) = inner.process.take() {
                shutdown_host_process(proc_item).await;
                self.clear_snapshot();
            }
        }
        Ok(was_tracked)
    }

    pub async fn update_layout(
        &self,
        app_id: &str,
        x: Option<i32>,
        y: Option<i32>,
        width: Option<u32>,
        height: Option<u32>,
        opacity: Option<f64>,
    ) -> Result<(), String> {
        let control_pipe = {
            let inner = self.inner.lock().await;
            let Some(proc_ref) = inner.process.as_ref() else {
                return Ok(());
            };
            if !proc_ref.active_widgets.contains_key(app_id) {
                return Ok(());
            }
            proc_ref.control_pipe.clone()
        };
        let _ = rpc_call_with_timeout(
            &control_pipe,
            "update_widget_layout",
            json!({
                "app_id": app_id,
                "x": x,
                "y": y,
                "width": width,
                "height": height,
                "opacity": opacity,
            }),
            HOST_RPC_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    pub async fn set_layer(&self, app_id: &str, layer: WidgetLayer) -> Result<(), String> {
        let control_pipe = {
            let inner = self.inner.lock().await;
            let Some(proc_ref) = inner.process.as_ref() else {
                return Ok(());
            };
            if !proc_ref.active_widgets.contains_key(app_id) {
                return Ok(());
            }
            proc_ref.control_pipe.clone()
        };
        let _ = rpc_call_with_timeout(
            &control_pipe,
            "set_widget_layer",
            json!({
                "app_id": app_id,
                "layer": layer,
            }),
            HOST_RPC_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    pub async fn set_locked(&self, app_id: &str, locked: bool) -> Result<(), String> {
        let control_pipe = {
            let inner = self.inner.lock().await;
            let Some(proc_ref) = inner.process.as_ref() else {
                return Ok(());
            };
            if !proc_ref.active_widgets.contains_key(app_id) {
                return Ok(());
            }
            proc_ref.control_pipe.clone()
        };
        let _ = rpc_call_with_timeout(
            &control_pipe,
            "set_widget_locked",
            json!({
                "app_id": app_id,
                "locked": locked,
            }),
            HOST_RPC_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    pub async fn update_network_policy(
        &self,
        app_id: &str,
        policy: &RunnerNetworkPolicy,
    ) -> Result<(), String> {
        let control_pipe = {
            let inner = self.inner.lock().await;
            let Some(proc_ref) = inner.process.as_ref() else {
                return Ok(());
            };
            if !proc_ref.active_widgets.contains_key(app_id) {
                return Ok(());
            }
            proc_ref.control_pipe.clone()
        };
        let policy_val = serde_json::to_value(policy)
            .map_err(|e| format!("failed to serialize widget network policy: {e}"))?;
        let _ = rpc_call_with_timeout(
            &control_pipe,
            "update_network_policy",
            json!({
                "app_id": app_id,
                "policy": policy_val,
            }),
            HOST_RPC_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    pub async fn set_theme_tokens(&self, tokens: &WallpaperThemeTokens) {
        let control_pipe = {
            let inner = self.inner.lock().await;
            inner.process.as_ref().map(|p| p.control_pipe.clone())
        };
        let Some(pipe) = control_pipe else {
            return;
        };
        if let Ok(val) = serde_json::to_value(tokens) {
            let _ = rpc_call_with_timeout(
                &pipe,
                "set_theme_tokens",
                json!({ "tokens": val }),
                HOST_RPC_TIMEOUT,
            )
            .await;
        }
    }

    pub async fn focus_widget(&self, app_id: &str, flash: bool) -> Result<bool, String> {
        let control_pipe = {
            let inner = self.inner.lock().await;
            let Some(proc_ref) = inner.process.as_ref() else {
                return Ok(false);
            };
            if !proc_ref.active_widgets.contains_key(app_id) {
                return Ok(false);
            }
            proc_ref.control_pipe.clone()
        };
        let _ = rpc_call_with_timeout(
            &control_pipe,
            "focus_widget",
            json!({
                "app_id": app_id,
                "flash": flash,
            }),
            HOST_RPC_TIMEOUT,
        )
        .await?;
        Ok(true)
    }

    pub async fn mark_widget_closed(&self, app_id: &str, pid: u32) {
        let mut inner = self.inner.lock().await;
        let should_shutdown = if let Some(proc_ref) = inner.process.as_mut() {
            if proc_ref.pid == pid {
                proc_ref.active_widgets.remove(app_id);
                self.sync_snapshot(&proc_ref.active_widgets);
                proc_ref.active_widgets.is_empty()
            } else {
                false
            }
        } else {
            false
        };
        if should_shutdown {
            if let Some(proc_item) = inner.process.take() {
                shutdown_host_process(proc_item).await;
                self.clear_snapshot();
            }
        }
    }

    /// Best-effort per-origin storage purge (CDP `Storage.clearDataForOrigin`) and widget removal
    /// used during app uninstall so shared `widget-host` WebView2 userDataDir never retains
    /// cookies/localStorage/IndexedDB for deleted apps.
    pub async fn purge_origin_and_remove(&self, app_id: &str, origin: &str) {
        let mut inner = self.inner.lock().await;
        let Some(proc_ref) = inner.process.as_mut() else {
            return;
        };
        let control_pipe = proc_ref.control_pipe.clone();

        // Run CDP purge BEFORE removing the widget so at least one WebView is alive
        // even when `app_id` was the sole active widget.
        let _ = rpc_call_with_timeout(
            &control_pipe,
            "purge_widget_origin",
            json!({ "origin": origin }),
            HOST_RPC_TIMEOUT,
        )
        .await;

        if proc_ref.active_widgets.remove(app_id).is_some() {
            self.sync_snapshot(&proc_ref.active_widgets);
            let _ = rpc_call_with_timeout(
                &control_pipe,
                "remove_widget",
                json!({ "app_id": app_id }),
                HOST_RPC_TIMEOUT,
            )
            .await;
        }

        if proc_ref.active_widgets.is_empty() {
            if let Some(proc_item) = inner.process.take() {
                shutdown_host_process(proc_item).await;
                self.clear_snapshot();
            }
        }
    }

    pub async fn shutdown(&self) {
        let proc_item = {
            let mut inner = self.inner.lock().await;
            inner.shutting_down = true;
            inner.process.take()
        };
        self.clear_snapshot();
        if let Some(proc_item) = proc_item {
            shutdown_host_process(proc_item).await;
        }
    }
}

async fn shutdown_host_process(mut proc_item: WidgetHostProcess) {
    let _ = rpc_call_with_timeout(
        &proc_item.control_pipe,
        "shutdown",
        json!({}),
        Duration::from_secs(2),
    )
    .await;
    if tokio::time::timeout(HOST_SHUTDOWN_WAIT, proc_item.child.wait())
        .await
        .is_err()
    {
        let _ = proc_item.child.kill().await;
        let _ = proc_item.child.wait().await;
    }
}

async fn terminate_host_process(mut proc_item: WidgetHostProcess) {
    let _ = proc_item.child.kill().await;
    let _ = proc_item.child.wait().await;
}

async fn rpc_call_with_timeout(
    pipe_name: &str,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, String> {
    let pipe = pipe_name.to_string();
    let method_owned = method.to_string();
    let res = tokio::time::timeout(timeout, async move {
        let mut client = IpcClient::connect_once(&pipe).await?;
        client.call(&method_owned, params).await
    })
    .await;
    match res {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(IpcError::Rpc(rpc_err))) => Err(rpc_err.message),
        Ok(Err(err)) => Err(format!("widget-host IPC error on '{method}': {err}")),
        Err(_) => Err(format!("widget-host RPC '{method}' timed out")),
    }
}

fn resolve_runner_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("failed to locate fictild executable: {e}"))?
        .with_file_name("fictil-runner.exe");
    if !exe.is_file() {
        return Err(format!(
            "fictil-runner.exe not found next to fictild ({})",
            exe.display()
        ));
    }
    Ok(exe)
}
