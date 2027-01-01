use fictil_ipc::{IpcClient, IpcError};
use fictil_window::{
    capture_window_png, find_top_level_window_for_pids, get_extended_frame_bounds,
    get_monitor_work_area, get_window_dpi, BorderStyle, BrowserErrorEntry, PickedElementInfo,
    RunnerNetworkPolicy, WindowBoundsSnapshot, WindowMode,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_BROWSER_ERRORS: usize = 100;
const RUNNER_RPC_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Serialize)]
pub struct CompanionOpenRequest {
    pub app_id: String,
    pub requested_at_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct CaptureScreenshotReply {
    pub png_base64: String,
    pub width: u32,
    pub height: u32,
    pub source: String,
}

#[derive(Clone, Debug)]
struct RunnerControlEntry {
    pid: u32,
    hwnd: usize,
    control_pipe: String,
    mode: WindowMode,
    last_bounds: Option<WindowBoundsSnapshot>,
}

#[derive(Default)]
struct WindowHubInner {
    controls: HashMap<String, RunnerControlEntry>,
    browser_errors: HashMap<String, VecDeque<BrowserErrorEntry>>,
    picked_elements: HashMap<String, PickedElementInfo>,
    companion_requests: VecDeque<CompanionOpenRequest>,
}

#[derive(Clone, Default)]
pub struct WindowHub {
    inner: Arc<StdMutex<WindowHubInner>>,
}

impl WindowHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_control(
        &self,
        app_id: &str,
        pid: u32,
        hwnd: usize,
        control_pipe: String,
        mode: WindowMode,
    ) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.controls.insert(
            app_id.to_string(),
            RunnerControlEntry {
                pid,
                hwnd,
                control_pipe,
                mode,
                last_bounds: None,
            },
        );
    }

    pub fn unregister_control(&self, app_id: &str, pid: u32) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(inner.controls.get(app_id), Some(entry) if entry.pid == pid) {
            inner.controls.remove(app_id);
        }
    }

    pub fn remove_control(&self, app_id: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .controls
            .remove(app_id);
    }

    fn remove_control_if_pid(&self, app_id: &str, pid: u32) {
        self.unregister_control(app_id, pid);
    }

    pub fn clear_app(&self, app_id: &str) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.controls.remove(app_id);
        inner.browser_errors.remove(app_id);
        inner.picked_elements.remove(app_id);
        inner.companion_requests.retain(|r| r.app_id != app_id);
    }

    pub fn clear_all(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.controls.clear();
        inner.browser_errors.clear();
        inner.picked_elements.clear();
        inner.companion_requests.clear();
    }

    pub fn queue_companion_request(&self, app_id: &str) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.companion_requests.iter().any(|r| r.app_id == app_id) {
            return;
        }
        inner.companion_requests.push_back(CompanionOpenRequest {
            app_id: app_id.to_string(),
            requested_at_ms: current_unix_ms(),
        });
    }

    pub fn poll_companion_requests(&self) -> Vec<CompanionOpenRequest> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.companion_requests.drain(..).collect()
    }

    pub fn record_browser_error(&self, app_id: &str, mut entry: BrowserErrorEntry) {
        if entry.timestamp_ms == 0 {
            entry.timestamp_ms = current_unix_ms();
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ring = inner.browser_errors.entry(app_id.to_string()).or_default();
        if ring.len() >= MAX_BROWSER_ERRORS {
            ring.pop_front();
        }
        ring.push_back(entry);
    }

    pub fn get_browser_errors(&self, app_id: &str, clear: bool) -> Vec<BrowserErrorEntry> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(ring) = inner.browser_errors.get_mut(app_id) else {
            return Vec::new();
        };
        if clear {
            ring.drain(..).collect()
        } else {
            ring.iter().cloned().collect()
        }
    }

    pub fn set_picked_element(&self, app_id: &str, element: PickedElementInfo) {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .picked_elements
            .insert(app_id.to_string(), element);
    }

    pub fn get_picked_element(&self, app_id: &str) -> Option<PickedElementInfo> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .picked_elements
            .get(app_id)
            .cloned()
    }

    pub fn update_bounds(&self, app_id: &str, pid: u32, bounds: WindowBoundsSnapshot) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = inner.controls.get_mut(app_id) {
            if entry.pid == pid {
                entry.last_bounds = Some(bounds);
                if bounds.hwnd != 0 {
                    entry.hwnd = bounds.hwnd;
                }
            }
        }
    }

    pub async fn call_runner_control(
        &self,
        app_id: &str,
        method: &str,
        mut params: Value,
    ) -> Result<Value, String> {
        let (pid, control_pipe, mode) = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let entry = inner
                .controls
                .get(app_id)
                .ok_or_else(|| format!("no active runner control pipe for app '{app_id}'"))?;
            (entry.pid, entry.control_pipe.clone(), entry.mode)
        };

        if mode == WindowMode::Widget {
            if let Some(obj) = params.as_object_mut() {
                obj.entry("app_id")
                    .or_insert_with(|| Value::String(app_id.to_string()));
            }
        }

        let result = tokio::time::timeout(RUNNER_RPC_TIMEOUT, async move {
            let mut client = IpcClient::connect_once(&control_pipe).await?;
            client.call(method, params).await
        })
        .await;

        match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(IpcError::Rpc(rpc_err))) => Err(rpc_err.message),
            Ok(Err(err)) => {
                // Drop stale control entry on broken pipe / connect error so disconnects never wedge fictild.
                self.remove_control_if_pid(app_id, pid);
                Err(format!("runner control IPC failed for '{app_id}': {err}"))
            }
            Err(_) => {
                self.remove_control_if_pid(app_id, pid);
                Err(format!(
                    "runner control RPC '{method}' timed out for '{app_id}'"
                ))
            }
        }
    }

    pub fn broadcast_border_style(&self, style: BorderStyle) {
        let clamped = style.clamped();
        let targets: Vec<(String, u32, String)> = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner
                .controls
                .iter()
                .filter(|(_, entry)| entry.mode != WindowMode::Widget)
                .map(|(app_id, entry)| (app_id.clone(), entry.pid, entry.control_pipe.clone()))
                .collect()
        };

        for (app_id, pid, control_pipe) in targets {
            let hub = self.clone();
            tokio::spawn(async move {
                let res = tokio::time::timeout(RUNNER_RPC_TIMEOUT, async move {
                    let mut client = IpcClient::connect_once(&control_pipe).await?;
                    client
                        .call(
                            "set_border_style",
                            json!({
                                "visible": clamped.visible,
                                "width_px": clamped.width_px,
                            }),
                        )
                        .await
                })
                .await;
                if matches!(res, Err(_) | Ok(Err(IpcError::Io(_))) | Ok(Err(IpcError::ConnectionClosed)) | Ok(Err(IpcError::ConnectTimeout { .. }))) {
                    hub.remove_control_if_pid(&app_id, pid);
                }
            });
        }
    }

    pub fn broadcast_download_dir(&self, download_dir: Option<String>) {
        let targets: Vec<(String, u32, String)> = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner
                .controls
                .iter()
                .filter(|(_, entry)| entry.mode == WindowMode::Web)
                .map(|(app_id, entry)| (app_id.clone(), entry.pid, entry.control_pipe.clone()))
                .collect()
        };

        for (app_id, pid, control_pipe) in targets {
            let hub = self.clone();
            let dir = download_dir.clone();
            tokio::spawn(async move {
                let res = tokio::time::timeout(RUNNER_RPC_TIMEOUT, async move {
                    let mut client = IpcClient::connect_once(&control_pipe).await?;
                    client
                        .call(
                            "set_download_dir",
                            json!({
                                "download_dir": dir,
                            }),
                        )
                        .await
                })
                .await;
                if matches!(res, Err(_) | Ok(Err(IpcError::Io(_))) | Ok(Err(IpcError::ConnectionClosed)) | Ok(Err(IpcError::ConnectTimeout { .. }))) {
                    hub.remove_control_if_pid(&app_id, pid);
                }
            });
        }
    }

    pub async fn reload_page(&self, app_id: &str) {
        let is_web_or_widget = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            matches!(
                inner.controls.get(app_id),
                Some(e) if matches!(e.mode, WindowMode::Web | WindowMode::Widget)
            )
        };
        if is_web_or_widget {
            let _ = self.call_runner_control(app_id, "reload_page", json!({})).await;
        }
    }

    pub async fn update_network_policy(&self, app_id: &str, policy: &RunnerNetworkPolicy) {
        let is_web_or_widget = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            matches!(
                inner.controls.get(app_id),
                Some(e) if matches!(e.mode, WindowMode::Web | WindowMode::Widget)
            )
        };
        if is_web_or_widget {
            if let Ok(policy_val) = serde_json::to_value(policy) {
                let _ = self
                    .call_runner_control(
                        app_id,
                        "update_network_policy",
                        json!({ "policy": policy_val }),
                    )
                    .await;
            }
        }
    }

    pub async fn focus_window(&self, app_id: &str) -> Result<bool, String> {
        let Some((expected_pid, control_hwnd, mode)) = ({
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.controls.get(app_id).map(|e| (e.pid, e.hwnd, e.mode))
        }) else {
            return Ok(false);
        };

        let params = if mode == WindowMode::Widget {
            json!({ "flash": true })
        } else {
            json!({})
        };
        match self.call_runner_control(app_id, "focus_window", params).await {
            Ok(_) => Ok(true),
            Err(rpc_err) => {
                if control_hwnd != 0 && expected_pid != 0 {
                    if let Ok(true) = tokio::task::spawn_blocking(move || {
                        focus_hwnd(control_hwnd, expected_pid)
                    })
                    .await
                    {
                        return Ok(true);
                    }
                }
                Err(rpc_err)
            }
        }
    }

    pub async fn set_element_pick_mode(&self, app_id: &str, enabled: bool) -> Result<bool, String> {
        let mode = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.controls.get(app_id).map(|e| e.mode)
        };
        match mode {
            None | Some(WindowMode::Overlay) => Ok(false),
            Some(WindowMode::Web | WindowMode::Widget) => {
                self.call_runner_control(app_id, "set_pick_mode", json!({ "enabled": enabled }))
                    .await?;
                Ok(true)
            }
        }
    }

    pub async fn get_window_bounds(
        &self,
        app_id: &str,
        fallback_pids: Vec<u32>,
    ) -> Result<WindowBoundsSnapshot, String> {
        let control_info = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner
                .controls
                .get(app_id)
                .map(|e| (e.hwnd, e.mode, e.last_bounds))
        };

        if control_info.is_some() {
            if let Ok(val) = self
                .call_runner_control(app_id, "get_window_bounds", json!({}))
                .await
            {
                if let Ok(snapshot) = serde_json::from_value::<WindowBoundsSnapshot>(val) {
                    return Ok(snapshot);
                }
            }
        }

        let (control_hwnd, mode, cached) =
            control_info.unwrap_or((0, WindowMode::Overlay, None));
        let queried = tokio::task::spawn_blocking(move || {
            let hwnd = if control_hwnd != 0 {
                control_hwnd
            } else {
                find_top_level_window_for_pids(&fallback_pids)
                    .ok_or_else(|| "no visible window found for app".to_string())?
            };
            let rect = get_extended_frame_bounds(hwnd).map_err(|e| e.to_string())?;
            let work_area = get_monitor_work_area(hwnd).map_err(|e| e.to_string())?;
            let dpi = get_window_dpi(hwnd);
            let (visible, minimized) = query_window_visibility(hwnd);
            Ok::<_, String>(WindowBoundsSnapshot {
                hwnd,
                rect,
                work_area,
                dpi,
                visible,
                minimized,
                mode,
            })
        })
        .await
        .map_err(|e| format!("window bounds task failed: {e}"))?;

        match queried {
            Ok(snap) => Ok(snap),
            Err(err) => cached.ok_or(err),
        }
    }

    pub async fn capture_screenshot(
        &self,
        app_id: &str,
        fallback_pids: Vec<u32>,
    ) -> Result<CaptureScreenshotReply, String> {
        let control_info = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.controls.get(app_id).map(|e| (e.mode, e.hwnd))
        };

        if let Some((WindowMode::Web | WindowMode::Widget, _)) = control_info {
            if let Ok(val) = self
                .call_runner_control(app_id, "capture_preview", json!({}))
                .await
            {
                if let (Some(b64), Some(w), Some(h), Some(src)) = (
                    val.get("png_base64").and_then(Value::as_str),
                    val.get("width").and_then(Value::as_u64),
                    val.get("height").and_then(Value::as_u64),
                    val.get("source").and_then(Value::as_str),
                ) {
                    if let (Ok(width), Ok(height)) = (u32::try_from(w), u32::try_from(h)) {
                        return Ok(CaptureScreenshotReply {
                            png_base64: b64.to_string(),
                            width,
                            height,
                            source: src.to_string(),
                        });
                    }
                }
            }
        }

        let control_hwnd = control_info.map(|(_, hwnd)| hwnd).unwrap_or(0);
        tokio::task::spawn_blocking(move || {
            let hwnd = if control_hwnd != 0 {
                control_hwnd
            } else {
                find_top_level_window_for_pids(&fallback_pids)
                    .ok_or_else(|| "no visible window found to capture".to_string())?
            };
            let capture = capture_window_png(hwnd).map_err(|e| e.to_string())?;
            let source = serde_json::to_value(capture.source)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "windows_graphics_capture".to_string());
            use base64::Engine as _;
            let png_base64 = base64::engine::general_purpose::STANDARD.encode(&capture.png_bytes);
            Ok::<_, String>(CaptureScreenshotReply {
                png_base64,
                width: capture.width,
                height: capture.height,
                source,
            })
        })
        .await
        .map_err(|e| format!("screenshot capture task failed: {e}"))?
    }
}

pub fn validate_local_pipe_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(['\0', '\r', '\n', '"']) {
        return Err("control_pipe must be a non-empty local Named Pipe path".into());
    }
    const PREFIX: &str = r"\\.\pipe\";
    const RUNNER_PREFIX: &str = "fictil-runner-";
    const WIDGET_HOST_PREFIX: &str = "fictil-widget-host-";
    if !trimmed
        .get(..PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
    {
        return Err(r"control_pipe must start with \\.\pipe\".into());
    }
    let tail = &trimmed[PREFIX.len()..];
    let valid_runner =
        tail.starts_with(RUNNER_PREFIX) && tail.len() > RUNNER_PREFIX.len();
    let valid_widget_host =
        tail.starts_with(WIDGET_HOST_PREFIX) && tail.len() > WIDGET_HOST_PREFIX.len();
    if !valid_runner && !valid_widget_host {
        return Err("control_pipe must target an fictil-runner-* or fictil-widget-host-* pipe".into());
    }
    if tail.contains("..")
        || !tail
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("control_pipe name contains invalid characters".into());
    }
    Ok(trimmed.to_string())
}

pub fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(windows)]
fn query_window_visibility(hwnd: usize) -> (bool, bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    let handle = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: Win32 read-only queries tolerate invalid/stale HWNDs by returning FALSE.
    unsafe {
        (
            IsWindowVisible(handle).as_bool(),
            IsIconic(handle).as_bool(),
        )
    }
}

#[cfg(not(windows))]
fn query_window_visibility(_hwnd: usize) -> (bool, bool) {
    (false, false)
}

#[cfg(windows)]
fn focus_hwnd(hwnd: usize, expected_pid: u32) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowThreadProcessId, IsIconic, IsWindow, SetForegroundWindow, ShowWindowAsync,
        SW_RESTORE,
    };
    if hwnd == 0 || expected_pid == 0 {
        return false;
    }
    let handle = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: Win32 window queries and activation APIs tolerate invalid/stale HWNDs.
    unsafe {
        if !IsWindow(handle).as_bool() {
            return false;
        }
        let mut actual_pid: u32 = 0;
        let _ = GetWindowThreadProcessId(handle, Some(&mut actual_pid));
        if actual_pid == 0 || actual_pid != expected_pid {
            return false;
        }
        if IsIconic(handle).as_bool() {
            let _ = ShowWindowAsync(handle, SW_RESTORE);
        }
        SetForegroundWindow(handle).as_bool()
    }
}

#[cfg(not(windows))]
fn focus_hwnd(_hwnd: usize, _expected_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use fictil_ipc::{IpcServer, RpcError, RpcHandler};
    use tokio_util::sync::CancellationToken;

    struct FocusMockHandler {
        methods: Arc<StdMutex<Vec<String>>>,
    }

    #[async_trait]
    impl RpcHandler for FocusMockHandler {
        async fn handle(&self, method: &str, _params: Value) -> Result<Value, RpcError> {
            self.methods.lock().unwrap().push(method.to_string());
            match method {
                "focus_window" => Ok(json!({ "ok": true })),
                other => Err(RpcError::method_not_found(other)),
            }
        }
    }

    #[tokio::test]
    async fn focus_window_returns_false_when_unregistered_and_calls_runner_rpc() {
        let hub = WindowHub::new();
        assert_eq!(hub.focus_window("missing").await.unwrap(), false);

        let pipe = format!(r"\\.\pipe\fictil-runner-focus-{}", uuid::Uuid::new_v4());
        let server = IpcServer::bind(&pipe).unwrap();
        let methods = Arc::new(StdMutex::new(Vec::new()));
        let handler = Arc::new(FocusMockHandler {
            methods: Arc::clone(&methods),
        });
        let shutdown = CancellationToken::new();
        let srv_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            let _ = server.serve(handler, srv_shutdown).await;
        });

        hub.register_control("focus-demo", 1234, 0, pipe, WindowMode::Web);
        assert_eq!(hub.focus_window("focus-demo").await.unwrap(), true);
        assert_eq!(*methods.lock().unwrap(), vec!["focus_window".to_string()]);

        shutdown.cancel();
        let _ = task.await;
    }

    #[tokio::test]
    async fn focus_window_returns_err_and_drops_stale_entry_when_pipe_dead_and_hwnd_zero() {
        let hub = WindowHub::new();
        let pipe = format!(r"\\.\pipe\fictil-runner-dead-{}", uuid::Uuid::new_v4());
        hub.register_control("stale-demo", 9999, 0, pipe, WindowMode::Web);
        assert!(hub.focus_window("stale-demo").await.is_err());
        assert_eq!(hub.focus_window("stale-demo").await.unwrap(), false);
    }

    #[test]
    fn focus_hwnd_returns_false_for_zero_or_zero_pid() {
        assert!(!focus_hwnd(0, 1234));
        assert!(!focus_hwnd(1234, 0));
        assert!(!focus_hwnd(0, 0));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn focus_hwnd_and_focus_window_reject_mismatched_pid_on_live_hwnd() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
        };

        let hwnd = tokio::task::spawn_blocking(|| unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("fictil-focus-pid-test"),
                WINDOW_STYLE(0),
                0,
                0,
                16,
                16,
                None,
                None,
                None,
                None,
            )
            .expect("create temporary STATIC window");
            hwnd.0 as usize
        })
        .await
        .unwrap();

        let wrong_pid = std::process::id().wrapping_add(1).max(1);
        let hwnd_for_direct = hwnd;
        let direct_focused =
            tokio::task::spawn_blocking(move || focus_hwnd(hwnd_for_direct, wrong_pid))
                .await
                .unwrap();
        assert!(
            !direct_focused,
            "focus_hwnd must reject a live HWND owned by a different PID"
        );

        let hub = WindowHub::new();
        let dead_pipe = format!(r"\\.\pipe\fictil-runner-mismatch-{}", uuid::Uuid::new_v4());
        hub.register_control("mismatch-demo", wrong_pid, hwnd, dead_pipe, WindowMode::Web);
        assert!(
            hub.focus_window("mismatch-demo").await.is_err(),
            "focus_window must not report success when fallback HWND PID mismatches"
        );

        let hwnd_for_destroy = hwnd;
        tokio::task::spawn_blocking(move || unsafe {
            let _ = DestroyWindow(windows::Win32::Foundation::HWND(
                hwnd_for_destroy as *mut core::ffi::c_void,
            ));
        })
        .await
        .unwrap();
    }

    #[test]
    fn validate_local_pipe_name_rejects_remote_or_malformed_pipes() {
        assert!(validate_local_pipe_name(r"\\.\pipe\fictil-runner-demo-123").is_ok());
        assert!(validate_local_pipe_name(r"\\evil\pipe\fictil-runner-demo-123").is_err());
        assert!(validate_local_pipe_name(r"\\.\pipe\").is_err());
        assert!(validate_local_pipe_name(r"\\.\pipe\fictil-runner-").is_err());
        assert!(validate_local_pipe_name(r"\\.\pipe\other-service").is_err());
        assert!(validate_local_pipe_name(r"\\.\pipe\fictil-runner-a..b").is_err());
        assert!(validate_local_pipe_name(r"\\.\pipe\a\b").is_err());
        assert!(validate_local_pipe_name("€€€€").is_err());
        assert!(validate_local_pipe_name("€€€€€").is_err());
        assert!(validate_local_pipe_name("a€€€€").is_err());
        assert!(validate_local_pipe_name("").is_err());
    }
}
