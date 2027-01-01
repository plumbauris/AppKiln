use crate::control_ipc::{sanitize_url_for_report, CapturePreviewReply, MAX_BRIDGE_MESSAGE_BYTES};
use crate::network_filter::install_webview_network_filter;
use crate::web_mode::capture_webview_preview;
use async_trait::async_trait;
use fictil_core::WidgetLayer;
use fictil_ipc::{IpcClient, IpcServer, RpcError, RpcHandler};
use fictil_window::{
    apply_window_backdrop, enable_per_monitor_v2_dpi, get_extended_frame_bounds,
    get_monitor_work_area, get_window_dpi, set_process_aumid, BackdropKind, BrowserErrorEntry,
    PickedElementInfo, RunnerEventPayload, RunnerNetworkPolicy, WidgetHostRunnerConfig,
    WindowBoundsSnapshot, WindowCornerStyle, WindowMode,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
use tao::window::{Window, WindowBuilder, WindowId};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowExW, GetClassNameW, GetForegroundWindow, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindow, IsWindowVisible, PostThreadMessageW,
    SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE, GWL_STYLE, HTBOTTOM, HTBOTTOMLEFT,
    HTBOTTOMRIGHT, HTCAPTION, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HWND_BOTTOM,
    HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, MA_ACTIVATE, MSG, SC_MINIMIZE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_SHOWNOACTIVATE,
    WINEVENT_OUTOFCONTEXT, WM_DESTROY, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_QUIT,
    WM_SYSCOMMAND, WM_USER, WM_WINDOWPOSCHANGING, WINDOWPOS, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
};
use windows_wv2::core::PCWSTR as Wv2PCWSTR;
use wry::{WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows};

const DEFAULT_BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection";
const WIDGET_BRIDGE_SCRIPT_TEMPLATE: &str = include_str!("widget_bridge_script.js");
const WIDGET_SUBCLASS_ID: usize = (WM_USER + 0x311) as usize;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const DAEMON_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const DAEMON_RPC_TIMEOUT: Duration = Duration::from_secs(2);
const LAYOUT_DEBOUNCE: Duration = Duration::from_millis(240);
const RESIZE_EDGE_PX: i32 = 8;
const PURGE_ORIGIN_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_ERROR_MESSAGE_CHARS: usize = 1024;
const MAX_ELEMENT_TEXT_CHARS: usize = 200;

static DESKTOP_SHOW_ACTIVE: AtomicBool = AtomicBool::new(false);
static FOREGROUND_PROXY: std::sync::OnceLock<std::sync::Mutex<Option<EventLoopProxy<HostEvent>>>> =
    std::sync::OnceLock::new();

#[derive(Clone, Debug, Deserialize)]
struct AddWidgetParams {
    app_id: String,
    title: String,
    url: String,
    #[serde(default)]
    x: Option<i32>,
    #[serde(default)]
    y: Option<i32>,
    #[serde(default = "default_w")]
    width: u32,
    #[serde(default = "default_h")]
    height: u32,
    #[serde(default = "default_min_w")]
    min_width: u32,
    #[serde(default = "default_min_h")]
    min_height: u32,
    #[serde(default = "default_true")]
    transparent: bool,
    #[serde(default)]
    layer: WidgetLayer,
    #[serde(default)]
    locked: bool,
    #[serde(default = "default_opacity")]
    opacity: f64,
    #[serde(default)]
    theme_tokens: Option<Value>,
    #[serde(default)]
    network_policy: Option<RunnerNetworkPolicy>,
}

fn default_w() -> u32 {
    320
}
fn default_h() -> u32 {
    240
}
fn default_min_w() -> u32 {
    220
}
fn default_min_h() -> u32 {
    140
}
fn default_true() -> bool {
    true
}
fn default_opacity() -> f64 {
    0.92
}

#[derive(Clone, Debug, Deserialize)]
struct AppIdParams {
    app_id: String,
}

#[derive(Clone, Debug, Deserialize)]
struct FocusWidgetParams {
    app_id: String,
    #[serde(default)]
    flash: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct UpdateLayoutParams {
    app_id: String,
    #[serde(default)]
    x: Option<i32>,
    #[serde(default)]
    y: Option<i32>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    opacity: Option<f64>,
}

#[derive(Clone, Debug, Deserialize)]
struct SetLayerParams {
    app_id: String,
    layer: WidgetLayer,
}

#[derive(Clone, Debug, Deserialize)]
struct SetLockedParams {
    app_id: String,
    locked: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct SetPickModeParams {
    app_id: String,
    enabled: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct SetThemeTokensParams {
    tokens: Value,
}

#[derive(Clone, Debug, Deserialize)]
struct PurgeOriginParams {
    origin: String,
}

#[derive(Clone, Debug, Deserialize)]
struct UpdateWidgetNetworkPolicyParams {
    app_id: String,
    policy: RunnerNetworkPolicy,
}

#[derive(Clone, Debug, Serialize)]
struct ActiveWidgetSummary {
    app_id: String,
    hwnd: usize,
    layer: WidgetLayer,
    locked: bool,
}

#[derive(Debug)]
enum HostCommand {
    AddWidget {
        params: AddWidgetParams,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    RemoveWidget {
        app_id: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    UpdateLayout {
        params: UpdateLayoutParams,
        reply: oneshot::Sender<Result<(), String>>,
    },
    SetLayer {
        app_id: String,
        layer: WidgetLayer,
        reply: oneshot::Sender<Result<(), String>>,
    },
    SetLocked {
        app_id: String,
        locked: bool,
        reply: oneshot::Sender<Result<(), String>>,
    },
    SetThemeTokens {
        tokens: Value,
        reply: oneshot::Sender<Result<(), String>>,
    },
    CaptureWidget {
        app_id: String,
        reply: oneshot::Sender<Result<CapturePreviewReply, String>>,
    },
    SetPickMode {
        app_id: String,
        enabled: bool,
        reply: oneshot::Sender<Result<(), String>>,
    },
    ReloadWidget {
        app_id: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    FocusWidget {
        app_id: String,
        flash: bool,
        reply: oneshot::Sender<Result<(), String>>,
    },
    GetWidgetBounds {
        app_id: String,
        reply: oneshot::Sender<Result<WindowBoundsSnapshot, String>>,
    },
    ListActiveWidgets {
        reply: oneshot::Sender<Result<Vec<ActiveWidgetSummary>, String>>,
    },
    PurgeWidgetOrigin {
        origin: String,
        reply: oneshot::Sender<Result<bool, String>>,
    },
    UpdateNetworkPolicy {
        app_id: String,
        policy: RunnerNetworkPolicy,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Shutdown {
        reply: oneshot::Sender<Result<(), String>>,
    },
}

#[derive(Debug)]
enum HostEvent {
    Command(HostCommand),
    BridgeAction {
        app_id: String,
        action: WidgetBridgeAction,
    },
    LayoutDebounceTick {
        app_id: String,
        ticket: u64,
    },
    DesktopForegroundChanged(bool),
}

#[derive(Debug, PartialEq)]
pub(crate) enum WidgetBridgeAction {
    StartDrag,
    ToggleLayer,
    ToggleLock,
    Hide,
    Event(RunnerEventPayload),
}

struct SubclassSharedState {
    layer_top: AtomicBool,
    locked: AtomicBool,
}

struct WidgetEntry {
    app_id: String,
    title: String,
    nonce_json: String,
    hwnd: usize,
    window_id: WindowId,
    layer: WidgetLayer,
    locked: bool,
    opacity: f64,
    subclass_state: Arc<SubclassSharedState>,
    layout_gen: Arc<AtomicU64>,
    network_policy: Arc<RwLock<RunnerNetworkPolicy>>,
    // Drop WebView before Window so WebView2 detaches cleanly.
    webview: WebView,
    window: Window,
}

impl WidgetEntry {
    fn sync_js_state(&self) {
        let payload = json!({
            "type": "set_state",
            "layer": self.layer.as_str(),
            "locked": self.locked,
            "title": self.title,
            "opacity": self.opacity,
        });
        let js = format!(
            "window.__fictilWidgetCmd && window.__fictilWidgetCmd({}, {});",
            self.nonce_json, payload
        );
        let _ = self.webview.evaluate_script(&js);
    }

    fn apply_theme_tokens(&self, tokens: &Value) {
        let payload = json!({
            "type": "set_theme_tokens",
            "tokens": tokens,
        });
        let js = format!(
            "window.__fictilWidgetCmd && window.__fictilWidgetCmd({}, {});",
            self.nonce_json, payload
        );
        let _ = self.webview.evaluate_script(&js);
    }

    fn flash_attention(&self) {
        let js = format!(
            "window.__fictilWidgetCmd && window.__fictilWidgetCmd({}, {{\"type\":\"flash_attention\"}});",
            self.nonce_json
        );
        let _ = self.webview.evaluate_script(&js);
    }

    fn set_pick_mode(&self, enabled: bool) -> Result<(), String> {
        let js = format!(
            "window.__fictilWidgetCmd && window.__fictilWidgetCmd({}, {{\"type\":\"set_pick_mode\",\"enabled\":{enabled}}});",
            self.nonce_json
        );
        self.webview.evaluate_script(&js).map_err(|e| e.to_string())
    }
}

struct OutboundDaemonEvent {
    app_id: String,
    event: RunnerEventPayload,
}

struct WidgetHostIpc {
    event_tx: mpsc::Sender<OutboundDaemonEvent>,
    shutdown: CancellationToken,
    worker: Option<JoinHandle<()>>,
}

impl WidgetHostIpc {
    fn start(
        control_pipe: String,
        daemon_pipe: Option<String>,
        proxy: EventLoopProxy<HostEvent>,
    ) -> Result<Self, String> {
        let (event_tx, event_rx) = mpsc::channel::<OutboundDaemonEvent>(256);
        let shutdown = CancellationToken::new();
        let server_shutdown = shutdown.clone();
        let (ready_tx, ready_rx) = oneshot::channel::<Result<(), String>>();
        let pid = std::process::id();

        let handler = Arc::new(WidgetHostRpcHandler { proxy });

        let worker = thread::Builder::new()
            .name("fictil-widget-host-ipc".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!("widget-host runtime failed: {err}")));
                        return;
                    }
                };
                rt.block_on(async move {
                    let server = match IpcServer::bind(&control_pipe) {
                        Ok(srv) => srv,
                        Err(err) => {
                            let _ = ready_tx.send(Err(format!(
                                "failed to bind widget-host control pipe '{control_pipe}': {err}"
                            )));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));

                    let reporter_shutdown = server_shutdown.clone();
                    let serve_fut = server.serve(handler, server_shutdown);
                    let report_fut =
                        run_widget_event_reporter(pid, daemon_pipe, event_rx, reporter_shutdown);
                    let (serve_res, ()) = tokio::join!(serve_fut, report_fut);
                    if let Err(err) = serve_res {
                        eprintln!("fictil-runner widget-host control pipe error: {err}");
                    }
                });
            })
            .map_err(|e| format!("failed to spawn widget-host IPC thread: {e}"))?;

        match ready_rx.blocking_recv() {
            Ok(Ok(())) => Ok(Self {
                event_tx,
                shutdown,
                worker: Some(worker),
            }),
            Ok(Err(err)) => {
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                let _ = worker.join();
                Err("widget-host IPC thread exited before binding control pipe".into())
            }
        }
    }

    fn emit(&self, app_id: &str, event: RunnerEventPayload) {
        let _ = self.event_tx.try_send(OutboundDaemonEvent {
            app_id: app_id.to_string(),
            event,
        });
    }

    fn finish(&mut self) {
        self.shutdown.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for WidgetHostIpc {
    fn drop(&mut self) {
        self.finish();
    }
}

async fn run_widget_event_reporter(
    pid: u32,
    daemon_pipe: Option<String>,
    mut rx: mpsc::Receiver<OutboundDaemonEvent>,
    shutdown: CancellationToken,
) {
    let Some(pipe) = daemon_pipe else {
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                item = rx.recv() => {
                    if item.is_none() {
                        break;
                    }
                }
            }
        }
        return;
    };

    let mut client = tokio::select! {
        _ = shutdown.cancelled() => return,
        res = IpcClient::connect_with_retry(&pipe, DAEMON_CONNECT_TIMEOUT) => res.ok(),
    };

    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            maybe = rx.recv() => {
                let Some(item) = maybe else {
                    break;
                };
                if client.is_none() {
                    client = IpcClient::connect_once(&pipe).await.ok();
                }
                if let Some(c) = client.as_mut() {
                    let params = json!({
                        "app_id": item.app_id,
                        "pid": pid,
                        "event": item.event,
                    });
                    if tokio::time::timeout(
                        DAEMON_RPC_TIMEOUT,
                        c.call("report_runner_event", params),
                    )
                    .await
                    .is_err()
                    {
                        client = None;
                    }
                }
            }
        }
    }
}

struct WidgetHostRpcHandler {
    proxy: EventLoopProxy<HostEvent>,
}

impl WidgetHostRpcHandler {
    async fn dispatch<T>(
        &self,
        make_cmd: impl FnOnce(oneshot::Sender<Result<T, String>>) -> HostCommand,
    ) -> Result<T, RpcError> {
        let (tx, rx) = oneshot::channel();
        if self.proxy.send_event(HostEvent::Command(make_cmd(tx))).is_err() {
            return Err(RpcError::internal("widget-host event loop is closed"));
        }
        match tokio::time::timeout(COMMAND_TIMEOUT, rx).await {
            Ok(Ok(Ok(val))) => Ok(val),
            Ok(Ok(Err(msg))) => Err(RpcError::internal(msg)),
            Ok(Err(_)) => Err(RpcError::internal("widget-host dropped command reply")),
            Err(_) => Err(RpcError::internal("widget-host command timed out")),
        }
    }
}

#[async_trait]
impl RpcHandler for WidgetHostRpcHandler {
    async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "ping" => Ok(json!({ "ok": true, "mode": "widget-host", "pid": std::process::id() })),
            "add_widget" => {
                let parsed: AddWidgetParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.dispatch(|reply| HostCommand::AddWidget {
                    params: parsed,
                    reply,
                })
                .await
            }
            "remove_widget" => {
                let parsed: AppIdParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.dispatch(|reply| HostCommand::RemoveWidget {
                    app_id: parsed.app_id,
                    reply,
                })
                .await?;
                Ok(json!({ "ok": true }))
            }
            "update_widget_layout" => {
                let parsed: UpdateLayoutParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.dispatch(|reply| HostCommand::UpdateLayout {
                    params: parsed,
                    reply,
                })
                .await?;
                Ok(json!({ "ok": true }))
            }
            "set_widget_layer" => {
                let parsed: SetLayerParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.dispatch(|reply| HostCommand::SetLayer {
                    app_id: parsed.app_id,
                    layer: parsed.layer,
                    reply,
                })
                .await?;
                Ok(json!({ "ok": true }))
            }
            "set_widget_locked" => {
                let parsed: SetLockedParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.dispatch(|reply| HostCommand::SetLocked {
                    app_id: parsed.app_id,
                    locked: parsed.locked,
                    reply,
                })
                .await?;
                Ok(json!({ "ok": true }))
            }
            "set_theme_tokens" => {
                let parsed: SetThemeTokensParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.dispatch(|reply| HostCommand::SetThemeTokens {
                    tokens: parsed.tokens,
                    reply,
                })
                .await?;
                Ok(json!({ "ok": true }))
            }
            "capture_widget" | "capture_preview" => {
                let parsed: AppIdParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                let reply = self
                    .dispatch(|reply| HostCommand::CaptureWidget {
                        app_id: parsed.app_id,
                        reply,
                    })
                    .await?;
                serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()))
            }
            "set_pick_mode" => {
                let parsed: SetPickModeParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.dispatch(|reply| HostCommand::SetPickMode {
                    app_id: parsed.app_id,
                    enabled: parsed.enabled,
                    reply,
                })
                .await?;
                Ok(json!({ "ok": true }))
            }
            "reload_widget" | "reload_page" => {
                let parsed: AppIdParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.dispatch(|reply| HostCommand::ReloadWidget {
                    app_id: parsed.app_id,
                    reply,
                })
                .await?;
                Ok(json!({ "ok": true }))
            }
            "focus_widget" | "focus_window" => {
                let parsed: FocusWidgetParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.dispatch(|reply| HostCommand::FocusWidget {
                    app_id: parsed.app_id,
                    flash: parsed.flash,
                    reply,
                })
                .await?;
                Ok(json!({ "ok": true }))
            }
            "get_widget_bounds" | "get_window_bounds" => {
                let parsed: AppIdParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                let bounds = self
                    .dispatch(|reply| HostCommand::GetWidgetBounds {
                        app_id: parsed.app_id,
                        reply,
                    })
                    .await?;
                serde_json::to_value(bounds).map_err(|e| RpcError::internal(e.to_string()))
            }
            "list_active_widgets" => {
                let items = self
                    .dispatch(|reply| HostCommand::ListActiveWidgets { reply })
                    .await?;
                Ok(json!({ "widgets": items }))
            }
            "purge_widget_origin" => {
                let parsed: PurgeOriginParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                let purged = self
                    .dispatch(|reply| HostCommand::PurgeWidgetOrigin {
                        origin: parsed.origin,
                        reply,
                    })
                    .await?;
                Ok(json!({ "ok": true, "purged": purged }))
            }
            "update_network_policy" => {
                let parsed: UpdateWidgetNetworkPolicyParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.dispatch(|reply| HostCommand::UpdateNetworkPolicy {
                    app_id: parsed.app_id,
                    policy: parsed.policy,
                    reply,
                })
                .await?;
                Ok(json!({ "ok": true }))
            }
            "shutdown" => {
                self.dispatch(|reply| HostCommand::Shutdown { reply })
                    .await?;
                Ok(json!({ "ok": true }))
            }
            other => Err(RpcError::method_not_found(other)),
        }
    }
}

struct LayoutDebouncer {
    tx: Option<std_mpsc::Sender<(String, u64)>>,
    handle: Option<JoinHandle<()>>,
}

impl LayoutDebouncer {
    fn new(proxy: EventLoopProxy<HostEvent>) -> Self {
        let (tx, rx) = std_mpsc::channel::<(String, u64)>();
        let handle = thread::Builder::new()
            .name("fictil-widget-layout-debounce".into())
            .spawn(move || {
                let mut pending: HashMap<String, (u64, std::time::Instant)> = HashMap::new();
                loop {
                    let next_wait = pending
                        .values()
                        .map(|(_, at)| at.saturating_duration_since(std::time::Instant::now()))
                        .min();
                    match next_wait {
                        None => match rx.recv() {
                            Ok((app_id, ticket)) => {
                                pending.insert(app_id, (ticket, std::time::Instant::now() + LAYOUT_DEBOUNCE));
                            }
                            Err(_) => break,
                        },
                        Some(wait) => match rx.recv_timeout(wait) {
                            Ok((app_id, ticket)) => {
                                pending.insert(app_id, (ticket, std::time::Instant::now() + LAYOUT_DEBOUNCE));
                            }
                            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                                let now = std::time::Instant::now();
                                let ready: Vec<(String, u64)> = pending
                                    .iter()
                                    .filter(|(_, (_, at))| *at <= now)
                                    .map(|(k, (t, _))| (k.clone(), *t))
                                    .collect();
                                for (app_id, ticket) in ready {
                                    pending.remove(&app_id);
                                    let _ = proxy.send_event(HostEvent::LayoutDebounceTick {
                                        app_id,
                                        ticket,
                                    });
                                }
                            }
                            Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
                        },
                    }
                }
            })
            .ok();
        Self {
            tx: handle.as_ref().map(|_| tx),
            handle,
        }
    }

    fn schedule(&self, app_id: &str, ticket: u64) {
        if let Some(tx) = &self.tx {
            let _ = tx.send((app_id.to_string(), ticket));
        }
    }

    fn stop(&mut self) {
        drop(self.tx.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct DesktopForegroundMonitor {
    thread_id: u32,
    handle: Option<JoinHandle<()>>,
}

impl DesktopForegroundMonitor {
    fn start(proxy: EventLoopProxy<HostEvent>) -> Option<Self> {
        let cell = FOREGROUND_PROXY.get_or_init(|| std::sync::Mutex::new(None));
        if let Ok(mut guard) = cell.lock() {
            *guard = Some(proxy);
        }
        let (tid_tx, tid_rx) = std_mpsc::sync_channel::<u32>(1);
        let handle = thread::Builder::new()
            .name("fictil-widget-win-d-hook".into())
            .spawn(move || unsafe {
                let tid = windows::Win32::System::Threading::GetCurrentThreadId();
                let _ = tid_tx.send(tid);
                let hook: HWINEVENTHOOK = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    None,
                    Some(foreground_win_event_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if !hook.is_invalid() {
                    let _ = UnhookWinEvent(hook);
                }
            })
            .ok()?;
        let thread_id = tid_rx.recv_timeout(Duration::from_secs(2)).ok()?;
        Some(Self {
            thread_id,
            handle: Some(handle),
        })
    }

    fn stop(&mut self) {
        if let Some(cell) = FOREGROUND_PROXY.get() {
            if let Ok(mut guard) = cell.lock() {
                *guard = None;
            }
        }
        if self.thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            self.thread_id = 0;
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for DesktopForegroundMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

unsafe extern "system" fn foreground_win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    let is_shell = is_desktop_shell_window(hwnd);
    if let Some(cell) = FOREGROUND_PROXY.get() {
        if let Ok(guard) = cell.lock() {
            if let Some(proxy) = guard.as_ref() {
                let _ = proxy.send_event(HostEvent::DesktopForegroundChanged(is_shell));
            }
        }
    }
}

fn is_desktop_shell_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() || !unsafe { IsWindow(hwnd).as_bool() } {
        return false;
    }
    let mut class_buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut class_buf) };
    if len <= 0 {
        return false;
    }
    let class_name = String::from_utf16_lossy(&class_buf[..len as usize]);
    if is_desktop_shell_class_name(&class_name) {
        if class_name == "Progman" {
            return true;
        }
        // Only treat WorkerW hosting SHELLDLL_DefView as the active Show-Desktop surface.
        let def_view =
            unsafe { FindWindowExW(hwnd, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null()) };
        return def_view.is_ok_and(|h| !h.0.is_null());
    }
    false
}

pub(crate) fn is_desktop_shell_class_name(class_name: &str) -> bool {
    matches!(class_name, "Progman" | "WorkerW")
}

pub(crate) fn compute_border_hit_test(
    cursor_x: i32,
    cursor_y: i32,
    rect: RECT,
    edge_px: i32,
    locked: bool,
) -> Option<isize> {
    if locked {
        return None;
    }
    let edge = edge_px.max(2);
    let left = cursor_x >= rect.left && cursor_x < rect.left.saturating_add(edge);
    let right = cursor_x <= rect.right && cursor_x > rect.right.saturating_sub(edge);
    let top = cursor_y >= rect.top && cursor_y < rect.top.saturating_add(edge);
    let bottom = cursor_y <= rect.bottom && cursor_y > rect.bottom.saturating_sub(edge);
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(HTTOPLEFT as isize),
        (_, true, true, _) => Some(HTTOPRIGHT as isize),
        (true, _, _, true) => Some(HTBOTTOMLEFT as isize),
        (_, true, _, true) => Some(HTBOTTOMRIGHT as isize),
        (true, _, _, _) => Some(HTLEFT as isize),
        (_, true, _, _) => Some(HTRIGHT as isize),
        (_, _, true, _) => Some(HTTOP as isize),
        (_, _, _, true) => Some(HTBOTTOM as isize),
        _ => None,
    }
}

unsafe extern "system" fn widget_window_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id_subclass: usize,
    dw_ref_data: usize,
) -> LRESULT {
    let state = if dw_ref_data != 0 {
        Some(&*(dw_ref_data as *const SubclassSharedState))
    } else {
        None
    };

    match msg {
        WM_MOUSEACTIVATE => {
            // Allow interactive widgets (e.g. sticky notes) to acquire normal keyboard focus
            // when clicked, while WM_WINDOWPOSCHANGING keeps desktop-layer widgets at HWND_BOTTOM.
            return LRESULT(MA_ACTIVATE as isize);
        }
        WM_WINDOWPOSCHANGING => {
            if let Some(st) = state {
                let is_top = st.layer_top.load(Ordering::Acquire);
                let show_desktop = DESKTOP_SHOW_ACTIVE.load(Ordering::Acquire);
                if !is_top && !show_desktop && lparam.0 != 0 {
                    let wp = &mut *(lparam.0 as *mut WINDOWPOS);
                    wp.hwndInsertAfter = HWND_BOTTOM;
                    wp.flags &= !SWP_NOZORDER;
                }
            }
        }
        WM_SYSCOMMAND => {
            // Prevent Win+D / Show Desktop from minimizing desktop widgets.
            if (wparam.0 & 0xFFF0) == (SC_MINIMIZE as usize) {
                return LRESULT(0);
            }
        }
        WM_NCHITTEST => {
            if let Some(st) = state {
                if !st.locked.load(Ordering::Acquire) {
                    let mut rect = RECT::default();
                    if GetWindowRect(hwnd, &mut rect).is_ok() {
                        let x = (lparam.0 as u32 & 0xFFFF) as i16 as i32;
                        let y = ((lparam.0 as u32 >> 16) & 0xFFFF) as i16 as i32;
                        let dpi = get_window_dpi(hwnd.0 as usize).max(96);
                        let edge = ((f64::from(RESIZE_EDGE_PX) * f64::from(dpi)) / 96.0).round() as i32;
                        if let Some(hit) = compute_border_hit_test(x, y, rect, edge, false) {
                            return LRESULT(hit);
                        }
                    }
                }
            }
        }
        WM_DESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(widget_window_subclass_proc), id_subclass);
            if dw_ref_data != 0 {
                // Reclaim the Arc clone handed to SetWindowSubclass exactly once.
                let _ = Arc::from_raw(dw_ref_data as *const SubclassSharedState);
            }
        }
        _ => {}
    }

    DefSubclassProc(hwnd, msg, wparam, lparam)
}

fn configure_widget_hwnd(
    hwnd: usize,
    layer: WidgetLayer,
    transparent: bool,
    subclass_state: Arc<SubclassSharedState>,
) {
    let handle = HWND(hwnd as *mut c_void);
    unsafe {
        // Strip minimize/maximize chrome capabilities while keeping resizeable frameless popup behavior.
        let style = GetWindowLongPtrW(handle, GWL_STYLE);
        let next_style = style & !((WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0) as isize);
        let _ = SetWindowLongPtrW(handle, GWL_STYLE, next_style);

        // Keep out of Taskbar / Alt+Tab without blocking interactive keyboard activation.
        let ex_style = GetWindowLongPtrW(handle, GWL_EXSTYLE);
        let next_ex = (ex_style | (WS_EX_TOOLWINDOW.0 as isize))
            & !((WS_EX_APPWINDOW.0 | WS_EX_NOACTIVATE.0) as isize);
        let _ = SetWindowLongPtrW(handle, GWL_EXSTYLE, next_ex);

        let raw_arc = Arc::into_raw(subclass_state);
        if !SetWindowSubclass(
            handle,
            Some(widget_window_subclass_proc),
            WIDGET_SUBCLASS_ID,
            raw_arc as usize,
        )
        .as_bool()
        {
            let _ = Arc::from_raw(raw_arc);
        }
    }

    let backdrop = if transparent {
        BackdropKind::None
    } else {
        BackdropKind::Acrylic
    };
    let _ = apply_window_backdrop(hwnd as isize, backdrop, WindowCornerStyle::Round, false);
    apply_widget_layer_z_order(hwnd, layer);
}

fn apply_widget_layer_z_order(hwnd: usize, layer: WidgetLayer) {
    let handle = HWND(hwnd as *mut c_void);
    let insert_after = match layer {
        WidgetLayer::Top => HWND_TOPMOST,
        WidgetLayer::Desktop => {
            if DESKTOP_SHOW_ACTIVE.load(Ordering::Acquire) {
                HWND_TOP
            } else {
                HWND_BOTTOM
            }
        }
    };
    unsafe {
        if layer == WidgetLayer::Desktop {
            // Drop TOPMOST flag first when moving from Top -> Desktop.
            let _ = SetWindowPos(
                handle,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        let _ = SetWindowPos(
            handle,
            insert_after,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

fn render_widget_bridge_script(
    nonce: &str,
    title: &str,
    layer: WidgetLayer,
    locked: bool,
    opacity: f64,
    theme_tokens: Option<&Value>,
) -> String {
    let title_json = serde_json::to_string(title).unwrap_or_else(|_| "\"Widget\"".to_string());
    let tokens_json = theme_tokens
        .and_then(|v| serde_json::to_string(v).ok())
        .unwrap_or_else(|| "null".to_string());
    WIDGET_BRIDGE_SCRIPT_TEMPLATE
        .replace("__FICTIL_NONCE__", nonce)
        .replace("__FICTIL_WIDGET_TITLE__", &title_json)
        .replace("__FICTIL_WIDGET_LAYER__", layer.as_str())
        .replace("__FICTIL_WIDGET_LOCKED__", if locked { "true" } else { "false" })
        .replace("__FICTIL_WIDGET_OPACITY__", &format!("{:.3}", opacity.clamp(0.3, 1.0)))
        .replace("__FICTIL_THEME_TOKENS__", &tokens_json)
}

pub(crate) fn classify_widget_bridge_message(
    raw: &str,
    expected_nonce: &str,
) -> Option<WidgetBridgeAction> {
    if raw.len() > MAX_BRIDGE_MESSAGE_BYTES {
        return None;
    }
    let Value::Object(obj) = serde_json::from_str::<Value>(raw).ok()? else {
        return None;
    };
    if obj.get("__fictil_widget").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let nonce = obj.get("nonce").and_then(Value::as_str)?;
    if nonce.len() != expected_nonce.len()
        || nonce
            .as_bytes()
            .iter()
            .zip(expected_nonce.as_bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            != 0
    {
        return None;
    }
    let msg_type = obj.get("type").and_then(Value::as_str)?;
    match msg_type {
        "widget_start_drag" => Some(WidgetBridgeAction::StartDrag),
        "widget_toggle_layer" => Some(WidgetBridgeAction::ToggleLayer),
        "widget_toggle_lock" => Some(WidgetBridgeAction::ToggleLock),
        "widget_hide" => Some(WidgetBridgeAction::Hide),
        "ear_tab_clicked" => Some(WidgetBridgeAction::Event(RunnerEventPayload::EarTabClicked)),
        "browser_error" => {
            let mut entry: BrowserErrorEntry =
                serde_json::from_value(obj.get("entry")?.clone()).ok()?;
            entry.message = entry.message.chars().take(MAX_ERROR_MESSAGE_CHARS).collect();
            entry.source = entry.source.as_deref().map(sanitize_url_for_report);
            if entry.timestamp_ms == 0 {
                entry.timestamp_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
            }
            Some(WidgetBridgeAction::Event(RunnerEventPayload::BrowserError {
                entry,
            }))
        }
        "element_picked" => {
            let mut element: PickedElementInfo =
                serde_json::from_value(obj.get("element")?.clone()).ok()?;
            element.text = element.text.chars().take(MAX_ELEMENT_TEXT_CHARS).collect();
            element.selector = element
                .selector
                .chars()
                .take(MAX_ERROR_MESSAGE_CHARS)
                .collect();
            element.page_url = element.page_url.as_deref().map(sanitize_url_for_report);
            Some(WidgetBridgeAction::Event(RunnerEventPayload::ElementPicked {
                element,
            }))
        }
        _ => None,
    }
}

fn query_widget_bounds(hwnd: usize) -> Result<WindowBoundsSnapshot, String> {
    let rect = get_extended_frame_bounds(hwnd).map_err(|e| e.to_string())?;
    let work_area = get_monitor_work_area(hwnd).map_err(|e| e.to_string())?;
    let dpi = get_window_dpi(hwnd);
    let handle = HWND(hwnd as *mut c_void);
    let visible = unsafe { IsWindowVisible(handle).as_bool() };
    let minimized = unsafe { IsIconic(handle).as_bool() };
    Ok(WindowBoundsSnapshot {
        hwnd,
        rect,
        work_area,
        dpi,
        visible,
        minimized,
        mode: WindowMode::Widget,
    })
}

fn query_monitor_id(hwnd: usize) -> Option<String> {
    let handle = HWND(hwnd as *mut c_void);
    unsafe {
        let mon = MonitorFromWindow(handle, MONITOR_DEFAULTTONEAREST);
        if mon.is_invalid() {
            return None;
        }
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(mon, (&mut info as *mut MONITORINFOEXW).cast()).as_bool() {
            return None;
        }
        let end = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let name = String::from_utf16_lossy(&info.szDevice[..end]);
        (!name.trim().is_empty()).then_some(name)
    }
}

fn default_widget_position(
    window: &Window,
    width_px: i32,
    height_px: i32,
    existing_count: usize,
) -> (i32, i32) {
    let work = window
        .primary_monitor()
        .or_else(|| window.current_monitor())
        .map(|m| {
            let pos = m.position();
            let size = m.size();
            (
                pos.x,
                pos.y,
                pos.x + size.width.min(i32::MAX as u32) as i32,
                pos.y + size.height.min(i32::MAX as u32) as i32,
            )
        })
        .unwrap_or((0, 0, 1920, 1040));
    let margin = 24;
    let cascade = (existing_count as i32 % 5) * 32;
    let x = (work.2 - width_px - margin - cascade).max(work.0 + margin);
    let y = (work.1 + 56 + cascade).min((work.3 - height_px - margin).max(work.1 + margin));
    (x, y)
}

fn purge_origin_via_cdp(webview: &WebView, origin: &str, reply: oneshot::Sender<Result<bool, String>>) {
    let method_wide: Vec<u16> = "Storage.clearDataForOrigin"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let params_json = json!({
        "origin": origin,
        "storageTypes": "all"
    })
    .to_string();
    let params_wide: Vec<u16> = params_json
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let reply_slot = Arc::new(std::sync::Mutex::new(Some(reply)));
    let slot_cb = Arc::clone(&reply_slot);
    let slot_timeout = Arc::clone(&reply_slot);
    let (done_tx, done_rx) = std_mpsc::sync_channel::<()>(1);
    let done_cb = done_tx.clone();

    let _ = thread::Builder::new()
        .name("fictil-purge-origin-timeout".into())
        .spawn(move || {
            if matches!(
                done_rx.recv_timeout(PURGE_ORIGIN_TIMEOUT),
                Err(std_mpsc::RecvTimeoutError::Timeout)
            ) {
                if let Some(tx) = slot_timeout.lock().ok().and_then(|mut g| g.take()) {
                    let _ = tx.send(Ok(false));
                }
            }
        });

    let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, _res| {
        let _ = done_cb.try_send(());
        if let Some(tx) = slot_cb.lock().ok().and_then(|mut g| g.take()) {
            let _ = tx.send(Ok(hr.is_ok()));
        }
        Ok(())
    }));

    let call_res = unsafe {
        webview.webview().CallDevToolsProtocolMethod(
            Wv2PCWSTR::from_raw(method_wide.as_ptr()),
            Wv2PCWSTR::from_raw(params_wide.as_ptr()),
            &handler,
        )
    };
    if let Err(err) = call_res {
        let _ = done_tx.try_send(());
        if let Some(tx) = reply_slot.lock().ok().and_then(|mut g| g.take()) {
            let _ = tx.send(Err(format!("CallDevToolsProtocolMethod failed: {err}")));
        }
    }
}

pub fn run(config: WidgetHostRunnerConfig) -> Result<(), String> {
    let _ = enable_per_monitor_v2_dpi();
    let _ = set_process_aumid("widget-host");

    fs::create_dir_all(&config.user_data_dir).map_err(|e| {
        format!(
            "failed to create widget-host user data dir '{}': {e}",
            config.user_data_dir.display()
        )
    })?;

    let event_loop = EventLoopBuilder::<HostEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let mut ipc = WidgetHostIpc::start(
        config.control_pipe.clone(),
        config.daemon_pipe.clone(),
        proxy.clone(),
    )?;
    let mut fg_monitor = DesktopForegroundMonitor::start(proxy.clone());
    let mut layout_debouncer = LayoutDebouncer::new(proxy.clone());

    let fg_now = unsafe { GetForegroundWindow() };
    DESKTOP_SHOW_ACTIVE.store(is_desktop_shell_window(fg_now), Ordering::Release);

    // Single shared WebContext for browser/GPU/network process pooling while keeping
    // Chromium's strict per-origin renderer isolation intact.
    let mut web_context = Some(WebContext::new(Some(config.user_data_dir.clone())));
    let additional_browser_args = format!("{DEFAULT_BROWSER_ARGS} --proxy-pac-url={}", config.pac_url);

    let mut widgets: HashMap<String, WidgetEntry> = HashMap::new();
    let mut window_to_app: HashMap<WindowId, String> = HashMap::new();
    let mut last_theme_tokens: Option<Value> = None;
    let mut exiting = false;

    event_loop.run(move |event, target, control_flow| {
        if !exiting {
            *control_flow = ControlFlow::Wait;
        }

        match event {
            Event::UserEvent(HostEvent::DesktopForegroundChanged(is_shell)) => {
                if exiting {
                    return;
                }
                let prev = DESKTOP_SHOW_ACTIVE.swap(is_shell, Ordering::AcqRel);
                if prev != is_shell {
                    for entry in widgets.values() {
                        if entry.layer == WidgetLayer::Desktop {
                            let handle = HWND(entry.hwnd as *mut c_void);
                            let insert_after = if is_shell { HWND_TOP } else { HWND_BOTTOM };
                            unsafe {
                                let _ = SetWindowPos(
                                    handle,
                                    insert_after,
                                    0,
                                    0,
                                    0,
                                    0,
                                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                                );
                            }
                        }
                    }
                }
            }
            Event::UserEvent(HostEvent::BridgeAction { app_id, action }) => {
                if exiting {
                    return;
                }
                match action {
                    WidgetBridgeAction::StartDrag => {
                        if let Some(entry) = widgets.get(&app_id) {
                            if !entry.locked {
                                let handle = HWND(entry.hwnd as *mut c_void);
                                unsafe {
                                    let _ = ReleaseCapture();
                                    let _ = SendMessageW(
                                        handle,
                                        WM_NCLBUTTONDOWN,
                                        WPARAM(HTCAPTION as usize),
                                        LPARAM(0),
                                    );
                                }
                            }
                        }
                    }
                    WidgetBridgeAction::ToggleLayer => {
                        if let Some(entry) = widgets.get_mut(&app_id) {
                            entry.layer = match entry.layer {
                                WidgetLayer::Desktop => WidgetLayer::Top,
                                WidgetLayer::Top => WidgetLayer::Desktop,
                            };
                            entry
                                .subclass_state
                                .layer_top
                                .store(entry.layer == WidgetLayer::Top, Ordering::Release);
                            apply_widget_layer_z_order(entry.hwnd, entry.layer);
                            entry.sync_js_state();
                            ipc.emit(&app_id, RunnerEventPayload::WidgetLayerToggled);
                        }
                    }
                    WidgetBridgeAction::ToggleLock => {
                        if let Some(entry) = widgets.get_mut(&app_id) {
                            entry.locked = !entry.locked;
                            entry
                                .subclass_state
                                .locked
                                .store(entry.locked, Ordering::Release);
                            entry.sync_js_state();
                            ipc.emit(&app_id, RunnerEventPayload::WidgetLockToggled);
                        }
                    }
                    WidgetBridgeAction::Hide => {
                        ipc.emit(&app_id, RunnerEventPayload::WidgetHideRequested);
                    }
                    WidgetBridgeAction::Event(payload) => {
                        ipc.emit(&app_id, payload);
                    }
                }
            }
            Event::UserEvent(HostEvent::LayoutDebounceTick { app_id, ticket }) => {
                if exiting {
                    return;
                }
                if let Some(entry) = widgets.get(&app_id) {
                    if entry.layout_gen.load(Ordering::SeqCst) == ticket {
                        if let Ok(bounds) = query_widget_bounds(entry.hwnd) {
                            let monitor_id = query_monitor_id(entry.hwnd);
                            ipc.emit(
                                &app_id,
                                RunnerEventPayload::WidgetLayoutChanged {
                                    x: bounds.rect.left,
                                    y: bounds.rect.top,
                                    width: bounds.rect.width().max(1) as u32,
                                    height: bounds.rect.height().max(1) as u32,
                                    monitor_id,
                                },
                            );
                            ipc.emit(&app_id, RunnerEventPayload::BoundsChanged { bounds });
                        }
                    }
                }
            }
            Event::UserEvent(HostEvent::Command(cmd)) => match cmd {
                HostCommand::AddWidget { params, reply } => {
                    let app_id = params.app_id.trim().to_ascii_lowercase();
                    if let Some(existing) = widgets.get(&app_id) {
                        if let Ok(bounds) = query_widget_bounds(existing.hwnd) {
                            let _ = reply.send(Ok(json!({
                                "hwnd": existing.hwnd,
                                "bounds": bounds,
                            })));
                        } else {
                            let _ = reply.send(Ok(json!({ "hwnd": existing.hwnd })));
                        }
                        return;
                    }
                    let Some(ctx) = web_context.as_mut() else {
                        let _ = reply.send(Err("widget-host WebContext is unavailable".into()));
                        return;
                    };

                    let width = params.width.max(params.min_width).max(120);
                    let height = params.height.max(params.min_height).max(80);
                    let window_res = WindowBuilder::new()
                        .with_title(&params.title)
                        .with_decorations(false)
                        .with_transparent(params.transparent)
                        .with_resizable(true)
                        .with_skip_taskbar(true)
                        .with_always_on_top(params.layer == WidgetLayer::Top)
                        .with_inner_size(LogicalSize::new(width, height))
                        .with_min_inner_size(LogicalSize::new(params.min_width, params.min_height))
                        .with_visible(false)
                        .build(target);
                    let window = match window_res {
                        Ok(w) => w,
                        Err(err) => {
                            let _ = reply.send(Err(format!("failed to create widget window: {err}")));
                            return;
                        }
                    };

                    let hwnd = window.hwnd() as usize;
                    let window_id = window.id();
                    let dpi = get_window_dpi(hwnd).max(96);
                    let phys_w = ((f64::from(width) * f64::from(dpi)) / 96.0).round() as i32;
                    let phys_h = ((f64::from(height) * f64::from(dpi)) / 96.0).round() as i32;
                    let (pos_x, pos_y) = match (params.x, params.y) {
                        (Some(x), Some(y)) => (x, y),
                        _ => default_widget_position(&window, phys_w, phys_h, widgets.len()),
                    };
                    window.set_outer_position(PhysicalPosition::new(pos_x, pos_y));

                    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
                    let nonce_json = serde_json::to_string(&nonce).unwrap_or_else(|_| "\"\"".into());
                    let tokens_ref = params.theme_tokens.as_ref().or(last_theme_tokens.as_ref());
                    let init_script = render_widget_bridge_script(
                        &nonce,
                        &params.title,
                        params.layer,
                        params.locked,
                        params.opacity,
                        tokens_ref,
                    );

                    let ipc_nonce = nonce.clone();
                    let ipc_app_id = app_id.clone();
                    let ipc_proxy = proxy.clone();
                    let mut wv_builder = WebViewBuilder::new_with_web_context(ctx)
                        .with_url(&params.url)
                        .with_transparent(params.transparent)
                        .with_additional_browser_args(additional_browser_args.clone())
                        .with_initialization_script(init_script)
                        .with_ipc_handler(move |req| {
                            if let Some(action) = classify_widget_bridge_message(req.body(), &ipc_nonce) {
                                let _ = ipc_proxy.send_event(HostEvent::BridgeAction {
                                    app_id: ipc_app_id.clone(),
                                    action,
                                });
                            }
                        });
                    if params.transparent {
                        wv_builder = wv_builder.with_background_color((0, 0, 0, 0));
                    }
                    let webview = match wv_builder.build(&window) {
                        Ok(wv) => wv,
                        Err(err) => {
                            let _ = reply.send(Err(format!("failed to create widget WebView2: {err}")));
                            return;
                        }
                    };

                    let network_policy = Arc::new(RwLock::new(
                        params.network_policy.clone().unwrap_or_default(),
                    ));
                    {
                        let blocked_proxy = proxy.clone();
                        let blocked_app_id = app_id.clone();
                        install_webview_network_filter(
                            &webview,
                            app_id.clone(),
                            Arc::clone(&network_policy),
                            Arc::new(move |host, port, reason| {
                                let _ = blocked_proxy.send_event(HostEvent::BridgeAction {
                                    app_id: blocked_app_id.clone(),
                                    action: WidgetBridgeAction::Event(
                                        RunnerEventPayload::NetworkBlocked { host, port, reason },
                                    ),
                                });
                            }),
                        );
                    }

                    let subclass_state = Arc::new(SubclassSharedState {
                        layer_top: AtomicBool::new(params.layer == WidgetLayer::Top),
                        locked: AtomicBool::new(params.locked),
                    });
                    configure_widget_hwnd(
                        hwnd,
                        params.layer,
                        params.transparent,
                        Arc::clone(&subclass_state),
                    );
                    unsafe {
                        let _ = ShowWindow(HWND(hwnd as *mut c_void), SW_SHOWNOACTIVATE);
                    }
                    apply_widget_layer_z_order(hwnd, params.layer);

                    let bounds = query_widget_bounds(hwnd).ok();
                    let entry = WidgetEntry {
                        app_id: app_id.clone(),
                        title: params.title,
                        nonce_json,
                        hwnd,
                        window_id,
                        layer: params.layer,
                        locked: params.locked,
                        opacity: params.opacity.clamp(0.3, 1.0),
                        subclass_state,
                        layout_gen: Arc::new(AtomicU64::new(0)),
                        network_policy,
                        webview,
                        window,
                    };
                    window_to_app.insert(window_id, app_id.clone());
                    widgets.insert(app_id, entry);

                    let _ = reply.send(Ok(json!({
                        "hwnd": hwnd,
                        "bounds": bounds,
                    })));
                }
                HostCommand::RemoveWidget { app_id, reply } => {
                    let key = app_id.trim().to_ascii_lowercase();
                    if let Some(entry) = widgets.remove(&key) {
                        window_to_app.remove(&entry.window_id);
                        drop(entry);
                        ipc.emit(&key, RunnerEventPayload::WindowClosed);
                    }
                    let _ = reply.send(Ok(()));
                }
                HostCommand::UpdateLayout { params, reply } => {
                    let key = params.app_id.trim().to_ascii_lowercase();
                    if let Some(entry) = widgets.get_mut(&key) {
                        if let (Some(x), Some(y)) = (params.x, params.y) {
                            entry.window.set_outer_position(PhysicalPosition::new(x, y));
                        }
                        if let (Some(w), Some(h)) = (params.width, params.height) {
                            entry
                                .window
                                .set_inner_size(PhysicalSize::new(w.max(120), h.max(80)));
                        }
                        if let Some(opacity) = params.opacity {
                            entry.opacity = opacity.clamp(0.3, 1.0);
                            entry.sync_js_state();
                        }
                        let _ = reply.send(Ok(()));
                    } else {
                        let _ = reply.send(Err(format!("widget '{key}' is not active")));
                    }
                }
                HostCommand::SetLayer {
                    app_id,
                    layer,
                    reply,
                } => {
                    let key = app_id.trim().to_ascii_lowercase();
                    if let Some(entry) = widgets.get_mut(&key) {
                        entry.layer = layer;
                        entry
                            .subclass_state
                            .layer_top
                            .store(layer == WidgetLayer::Top, Ordering::Release);
                        apply_widget_layer_z_order(entry.hwnd, layer);
                        entry.sync_js_state();
                        let _ = reply.send(Ok(()));
                    } else {
                        let _ = reply.send(Err(format!("widget '{key}' is not active")));
                    }
                }
                HostCommand::SetLocked {
                    app_id,
                    locked,
                    reply,
                } => {
                    let key = app_id.trim().to_ascii_lowercase();
                    if let Some(entry) = widgets.get_mut(&key) {
                        entry.locked = locked;
                        entry.subclass_state.locked.store(locked, Ordering::Release);
                        entry.sync_js_state();
                        let _ = reply.send(Ok(()));
                    } else {
                        let _ = reply.send(Err(format!("widget '{key}' is not active")));
                    }
                }
                HostCommand::SetThemeTokens { tokens, reply } => {
                    last_theme_tokens = Some(tokens.clone());
                    for entry in widgets.values() {
                        entry.apply_theme_tokens(&tokens);
                    }
                    let _ = reply.send(Ok(()));
                }
                HostCommand::CaptureWidget { app_id, reply } => {
                    let key = app_id.trim().to_ascii_lowercase();
                    if let Some(entry) = widgets.get(&key) {
                        capture_webview_preview(&entry.webview, entry.hwnd, reply);
                    } else {
                        let _ = reply.send(Err(format!("widget '{key}' is not active")));
                    }
                }
                HostCommand::SetPickMode {
                    app_id,
                    enabled,
                    reply,
                } => {
                    let key = app_id.trim().to_ascii_lowercase();
                    if let Some(entry) = widgets.get(&key) {
                        let _ = reply.send(entry.set_pick_mode(enabled));
                    } else {
                        let _ = reply.send(Err(format!("widget '{key}' is not active")));
                    }
                }
                HostCommand::ReloadWidget { app_id, reply } => {
                    let key = app_id.trim().to_ascii_lowercase();
                    if let Some(entry) = widgets.get(&key) {
                        let res = unsafe { entry.webview.webview().Reload() }
                            .map_err(|e| e.to_string());
                        let _ = reply.send(res);
                    } else {
                        let _ = reply.send(Err(format!("widget '{key}' is not active")));
                    }
                }
                HostCommand::FocusWidget {
                    app_id,
                    flash,
                    reply,
                } => {
                    let key = app_id.trim().to_ascii_lowercase();
                    if let Some(entry) = widgets.get(&key) {
                        let handle = HWND(entry.hwnd as *mut c_void);
                        unsafe {
                            let _ = ShowWindow(handle, SW_SHOWNOACTIVATE);
                            let _ = SetForegroundWindow(handle);
                        }
                        if flash {
                            entry.flash_attention();
                        }
                        let _ = reply.send(Ok(()));
                    } else {
                        let _ = reply.send(Err(format!("widget '{key}' is not active")));
                    }
                }
                HostCommand::GetWidgetBounds { app_id, reply } => {
                    let key = app_id.trim().to_ascii_lowercase();
                    if let Some(entry) = widgets.get(&key) {
                        let _ = reply.send(query_widget_bounds(entry.hwnd));
                    } else {
                        let _ = reply.send(Err(format!("widget '{key}' is not active")));
                    }
                }
                HostCommand::ListActiveWidgets { reply } => {
                    let items: Vec<ActiveWidgetSummary> = widgets
                        .values()
                        .map(|e| ActiveWidgetSummary {
                            app_id: e.app_id.clone(),
                            hwnd: e.hwnd,
                            layer: e.layer,
                            locked: e.locked,
                        })
                        .collect();
                    let _ = reply.send(Ok(items));
                }
                HostCommand::PurgeWidgetOrigin { origin, reply } => {
                    // CDP Storage.clearDataForOrigin on any WebView sharing the WebContext
                    // clears ONLY the specified origin's cookies/localStorage/IndexedDB/cache
                    // without touching sibling widgets.
                    if let Some(any_widget) = widgets.values().next() {
                        purge_origin_via_cdp(&any_widget.webview, &origin, reply);
                    } else {
                        let _ = reply.send(Ok(false));
                    }
                }
                HostCommand::UpdateNetworkPolicy {
                    app_id,
                    policy,
                    reply,
                } => {
                    let key = app_id.trim().to_ascii_lowercase();
                    if let Some(entry) = widgets.get(&key) {
                        if let Ok(mut guard) = entry.network_policy.write() {
                            *guard = policy;
                            let _ = reply.send(Ok(()));
                        } else {
                            let _ = reply.send(Err("widget network_policy lock poisoned".into()));
                        }
                    } else {
                        let _ = reply.send(Err(format!("widget '{key}' is not active")));
                    }
                }
                HostCommand::Shutdown { reply } => {
                    let _ = reply.send(Ok(()));
                    exiting = true;
                    layout_debouncer.stop();
                    if let Some(mut mon) = fg_monitor.take() {
                        mon.stop();
                    }
                    let closed_ids: Vec<String> = widgets.keys().cloned().collect();
                    widgets.clear();
                    window_to_app.clear();
                    drop(web_context.take());
                    for app_id in closed_ids {
                        ipc.emit(&app_id, RunnerEventPayload::WindowClosed);
                    }
                    ipc.finish();
                    *control_flow = ControlFlow::ExitWithCode(0);
                }
            },
            Event::WindowEvent {
                window_id,
                event: WindowEvent::Moved(_) | WindowEvent::Resized(_),
                ..
            } => {
                if !exiting {
                    if let Some(app_id) = window_to_app.get(&window_id) {
                        if let Some(entry) = widgets.get(app_id) {
                            let ticket = entry
                                .layout_gen
                                .fetch_add(1, Ordering::SeqCst)
                                .wrapping_add(1);
                            layout_debouncer.schedule(app_id, ticket);
                        }
                    }
                }
            }
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested | WindowEvent::Destroyed,
                ..
            } => {
                if !exiting {
                    if let Some(app_id) = window_to_app.remove(&window_id) {
                        if let Some(entry) = widgets.remove(&app_id) {
                            drop(entry);
                            ipc.emit(&app_id, RunnerEventPayload::WindowClosed);
                        }
                    }
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_widget_bridge_message_validates_nonce_and_routes_actions() {
        let valid_drag = r#"{"__fictil_widget":true,"nonce":"abc123","type":"widget_start_drag"}"#;
        assert_eq!(
            classify_widget_bridge_message(valid_drag, "abc123"),
            Some(WidgetBridgeAction::StartDrag)
        );
        assert_eq!(classify_widget_bridge_message(valid_drag, "wrong"), None);

        let toggle_layer = r#"{"__fictil_widget":true,"nonce":"abc123","type":"widget_toggle_layer"}"#;
        assert_eq!(
            classify_widget_bridge_message(toggle_layer, "abc123"),
            Some(WidgetBridgeAction::ToggleLayer)
        );

        let toggle_lock = r#"{"__fictil_widget":true,"nonce":"abc123","type":"widget_toggle_lock"}"#;
        assert_eq!(
            classify_widget_bridge_message(toggle_lock, "abc123"),
            Some(WidgetBridgeAction::ToggleLock)
        );

        let hide = r#"{"__fictil_widget":true,"nonce":"abc123","type":"widget_hide"}"#;
        assert_eq!(
            classify_widget_bridge_message(hide, "abc123"),
            Some(WidgetBridgeAction::Hide)
        );

        let companion = r#"{"__fictil_widget":true,"nonce":"abc123","type":"ear_tab_clicked"}"#;
        assert_eq!(
            classify_widget_bridge_message(companion, "abc123"),
            Some(WidgetBridgeAction::Event(RunnerEventPayload::EarTabClicked))
        );
    }

    #[test]
    fn border_hit_test_detects_all_edges_and_corners_and_respects_lock() {
        let rect = RECT {
            left: 100,
            top: 200,
            right: 420,
            bottom: 460,
        };
        assert_eq!(
            compute_border_hit_test(102, 202, rect, 8, false),
            Some(HTTOPLEFT as isize)
        );
        assert_eq!(
            compute_border_hit_test(418, 202, rect, 8, false),
            Some(HTTOPRIGHT as isize)
        );
        assert_eq!(
            compute_border_hit_test(102, 458, rect, 8, false),
            Some(HTBOTTOMLEFT as isize)
        );
        assert_eq!(
            compute_border_hit_test(418, 458, rect, 8, false),
            Some(HTBOTTOMRIGHT as isize)
        );
        assert_eq!(
            compute_border_hit_test(250, 203, rect, 8, false),
            Some(HTTOP as isize)
        );
        assert_eq!(
            compute_border_hit_test(250, 330, rect, 8, false),
            None
        );
        // Locked widgets disable border resize hit-testing completely.
        assert_eq!(compute_border_hit_test(102, 202, rect, 8, true), None);
    }

    #[test]
    fn desktop_shell_class_matcher_recognizes_progman_and_workerw_only() {
        assert!(is_desktop_shell_class_name("Progman"));
        assert!(is_desktop_shell_class_name("WorkerW"));
        assert!(!is_desktop_shell_class_name("Chrome_WidgetWin_1"));
        assert!(!is_desktop_shell_class_name("Shell_TrayWnd"));
    }

    #[test]
    fn render_widget_bridge_script_embeds_state_and_theme_tokens() {
        let tokens = json!({ "accent": "#b84a27", "glass_tint": "rgba(250,245,240,0.8)" });
        let rendered = render_widget_bridge_script(
            "nonce-xyz",
            "My \"Note\"",
            WidgetLayer::Top,
            true,
            0.88,
            Some(&tokens),
        );
        assert!(rendered.contains("const NONCE = \"nonce-xyz\";"));
        assert!(rendered.contains("let widgetLayer = \"top\";"));
        assert!(rendered.contains("let widgetLocked = true;"));
        assert!(rendered.contains("#b84a27"));
    }
}
