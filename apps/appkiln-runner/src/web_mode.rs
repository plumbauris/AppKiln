use crate::control_ipc::{
    classify_bridge_message, event_channel, BridgeMessageDecision, CapturePreviewReply,
    ControlHandle, RunnerCommand,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use kiln_window::{
    capture_window_png, enable_per_monitor_v2_dpi, get_extended_frame_bounds,
    get_monitor_work_area, get_window_dpi, set_process_aumid, CaptureSource, RunnerEventPayload,
    WebRunnerConfig, WindowBoundsSnapshot, WindowError, WindowMode, MAX_CAPTURE_PNG_BYTES,
};
use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::platform::windows::WindowExtWindows;
use tao::window::{Icon, Window, WindowBuilder};
use tokio::sync::oneshot;
use uuid::Uuid;
use webview2_com::CapturePreviewCompletedHandler;
use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, IsIconic, IsWindowVisible, SetForegroundWindow, WM_DESTROY, WM_USER,
};
use windows_wv2::Win32::Foundation::S_FALSE;
use windows_wv2::Win32::System::Com::{IStream, STREAM_SEEK_SET};
use windows_wv2::Win32::UI::Shell::SHCreateMemStream;
use wry::{PageLoadEvent, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows};

const DEFAULT_BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection";
const SMOKE_TIMEOUT: Duration = Duration::from_secs(15);
const BOUNDS_DEBOUNCE: Duration = Duration::from_millis(120);
const CAPTURE_PREVIEW_TIMEOUT: Duration = Duration::from_secs(3);
const WEBVIEW_CLOSE_SUBCLASS_ID: usize = (WM_USER + 0x201) as usize;
const BRIDGE_SCRIPT_TEMPLATE: &str = include_str!("bridge_script.js");
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const STREAM_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug)]
enum RunnerEvent {
    PageLoaded,
    SmokeDone(Result<(), String>),
    Command(RunnerCommand),
    BoundsDebounceTick(u64),
    CloseRequested,
}

unsafe extern "system" fn webview_container_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id_subclass: usize,
    dw_ref_data: usize,
) -> LRESULT {
    if msg == WM_DESTROY {
        // Reclaim the proxy before forwarding so it is dropped exactly once even if DefSubclassProc re-enters.
        let _ = RemoveWindowSubclass(hwnd, Some(webview_container_subclass_proc), id_subclass);
        if dw_ref_data != 0 {
            let proxy = Box::from_raw(dw_ref_data as *mut EventLoopProxy<RunnerEvent>);
            let _ = proxy.send_event(RunnerEvent::CloseRequested);
        }
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

/// Hooks `WM_DESTROY` on wry's internal `WRY_WEBVIEW` child container HWND.
/// In `wry` 0.58.2, `add_WindowCloseRequested` calls `DestroyWindow` on that child HWND
/// instead of the parent `tao` window, so JS `window.close()` would otherwise leave a zombie process.
fn watch_webview_container_destroy(
    window: &Window,
    proxy: EventLoopProxy<RunnerEvent>,
) -> Result<(), String> {
    let parent = HWND(window.hwnd() as *mut core::ffi::c_void);
    let child = unsafe { FindWindowExW(parent, HWND::default(), w!("WRY_WEBVIEW"), PCWSTR::null()) }
        .map_err(|e| format!("failed to locate WRY_WEBVIEW container window: {e}"))?;
    if child.0.is_null() {
        return Err("failed to locate WRY_WEBVIEW container window".into());
    }
    let raw_proxy = Box::into_raw(Box::new(proxy));
    let installed = unsafe {
        SetWindowSubclass(
            child,
            Some(webview_container_subclass_proc),
            WEBVIEW_CLOSE_SUBCLASS_ID,
            raw_proxy as usize,
        )
    };
    if !installed.as_bool() {
        unsafe { drop(Box::from_raw(raw_proxy)) };
        return Err("failed to subclass WRY_WEBVIEW container window".into());
    }
    Ok(())
}

fn render_bridge_script(nonce: &str, border_visible: bool, border_width_px: u32) -> String {
    let clamped_width = border_width_px.clamp(
        kiln_window::MIN_BORDER_WIDTH_PX,
        kiln_window::MAX_BORDER_WIDTH_PX,
    );
    BRIDGE_SCRIPT_TEMPLATE
        .replace("__KILN_NONCE__", nonce)
        .replace(
            "__KILN_BORDER_VISIBLE__",
            if border_visible { "true" } else { "false" },
        )
        .replace("__KILN_BORDER_WIDTH__", &clamped_width.to_string())
}

fn load_window_icon(path: &Path) -> Result<Icon, String> {
    let file = File::open(path)
        .map_err(|e| format!("failed to open icon '{}': {e}", path.display()))?;
    let icon_dir = ico::IconDir::read(BufReader::new(file))
        .map_err(|e| format!("failed to parse icon '{}': {e}", path.display()))?;
    let entry = icon_dir
        .entries()
        .iter()
        .max_by_key(|e| e.width() as u64 * e.height() as u64)
        .ok_or_else(|| format!("icon '{}' contains no images", path.display()))?;
    let image = entry
        .decode()
        .map_err(|e| format!("failed to decode icon '{}': {e}", path.display()))?;
    Icon::from_rgba(image.rgba_data().to_vec(), image.width(), image.height())
        .map_err(|e| format!("failed to create window icon from '{}': {e}", path.display()))
}

fn write_smoke_output(path: &Path, payload: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create smoke output directory '{}': {e}",
                    parent.display()
                )
            })?;
        }
    }
    fs::write(path, payload)
        .map_err(|e| format!("failed to write smoke output '{}': {e}", path.display()))
}

fn query_window_bounds(hwnd: usize) -> Result<WindowBoundsSnapshot, String> {
    let rect = get_extended_frame_bounds(hwnd).map_err(|e| e.to_string())?;
    let work_area = get_monitor_work_area(hwnd).map_err(|e| e.to_string())?;
    let dpi = get_window_dpi(hwnd);
    let handle = HWND(hwnd as *mut core::ffi::c_void);
    let visible = unsafe { IsWindowVisible(handle).as_bool() };
    let minimized = unsafe { IsIconic(handle).as_bool() };
    Ok(WindowBoundsSnapshot {
        hwnd,
        rect,
        work_area,
        dpi,
        visible,
        minimized,
        mode: WindowMode::Web,
    })
}

enum StreamReadError {
    TooLarge(String),
    Failed(String),
}

fn read_all_istream_bytes(stream: &IStream, max_bytes: usize) -> Result<Vec<u8>, StreamReadError> {
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }
        .map_err(|e| StreamReadError::Failed(format!("IStream::Seek failed: {e}")))?;

    let mut out = Vec::new();
    let mut chunk = vec![0u8; STREAM_CHUNK_BYTES];
    loop {
        let mut bytes_read = 0u32;
        let hr = unsafe {
            stream.Read(
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                Some(&mut bytes_read),
            )
        };
        if hr.is_err() {
            return Err(StreamReadError::Failed(format!(
                "IStream::Read failed: {hr:?}"
            )));
        }
        if bytes_read == 0 {
            break;
        }
        let n = bytes_read as usize;
        if out.len().saturating_add(n) > max_bytes {
            return Err(StreamReadError::TooLarge(format!(
                "WebView2 CapturePreview PNG exceeds limit {max_bytes} bytes"
            )));
        }
        out.extend_from_slice(&chunk[..n]);
        if hr == S_FALSE {
            break;
        }
    }
    Ok(out)
}

fn parse_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != PNG_MAGIC || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

fn spawn_capture_fallback(hwnd: usize, reply: oneshot::Sender<Result<CapturePreviewReply, String>>) {
    let reply_slot = Arc::new(std::sync::Mutex::new(Some(reply)));
    let slot_for_thread = Arc::clone(&reply_slot);
    let spawn_res = thread::Builder::new()
        .name("kiln-capture-fallback".into())
        .spawn(move || {
            let res = capture_window_png(hwnd)
                .map(|shot| CapturePreviewReply {
                    png_base64: BASE64_STANDARD.encode(&shot.png_bytes),
                    width: shot.width,
                    height: shot.height,
                    source: shot.source,
                })
                .map_err(|e: WindowError| e.to_string());
            if let Some(tx) = slot_for_thread.lock().ok().and_then(|mut g| g.take()) {
                let _ = tx.send(res);
            }
        });
    if let Err(err) = spawn_res {
        if let Some(tx) = reply_slot.lock().ok().and_then(|mut g| g.take()) {
            let _ = tx.send(Err(format!("failed to spawn capture fallback thread: {err}")));
        }
    }
}

fn capture_webview_preview(
    webview: &WebView,
    hwnd: usize,
    reply: oneshot::Sender<Result<CapturePreviewReply, String>>,
) {
    let handle = HWND(hwnd as *mut core::ffi::c_void);
    let can_capture_webview =
        unsafe { IsWindowVisible(handle).as_bool() && !IsIconic(handle).as_bool() };
    if !can_capture_webview {
        spawn_capture_fallback(hwnd, reply);
        return;
    }

    let mem_stream = unsafe { SHCreateMemStream(None) };
    let Some(stream) = mem_stream else {
        spawn_capture_fallback(hwnd, reply);
        return;
    };

    let stream_for_cb = stream.clone();
    let reply_slot = Arc::new(std::sync::Mutex::new(Some(reply)));
    let reply_for_cb = Arc::clone(&reply_slot);
    let reply_for_timeout = Arc::clone(&reply_slot);
    let (cancel_tx, cancel_rx) = mpsc::sync_channel::<()>(1);
    let cancel_for_cb = cancel_tx.clone();

    let _ = thread::Builder::new()
        .name("kiln-capture-timeout".into())
        .spawn(move || {
            if matches!(
                cancel_rx.recv_timeout(CAPTURE_PREVIEW_TIMEOUT),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                if let Some(reply) = reply_for_timeout.lock().ok().and_then(|mut g| g.take()) {
                    eprintln!(
                        "appkiln-runner CapturePreview timed out after {}ms, falling back",
                        CAPTURE_PREVIEW_TIMEOUT.as_millis()
                    );
                    spawn_capture_fallback(hwnd, reply);
                }
            }
        });

    let handler = CapturePreviewCompletedHandler::create(Box::new(move |result| {
        let _ = cancel_for_cb.try_send(());
        let Some(reply) = reply_for_cb.lock().ok().and_then(|mut g| g.take()) else {
            return Ok(());
        };
        if let Err(err) = result {
            eprintln!("appkiln-runner CapturePreview failed ({err}), falling back");
            spawn_capture_fallback(hwnd, reply);
            return Ok(());
        }
        match read_all_istream_bytes(&stream_for_cb, MAX_CAPTURE_PNG_BYTES) {
            Ok(bytes) => {
                if let Some((width, height)) = parse_png_dimensions(&bytes) {
                    let _ = reply.send(Ok(CapturePreviewReply {
                        png_base64: BASE64_STANDARD.encode(&bytes),
                        width,
                        height,
                        source: CaptureSource::WebView2,
                    }));
                } else {
                    eprintln!(
                        "appkiln-runner CapturePreview returned {} non-PNG bytes, falling back",
                        bytes.len()
                    );
                    spawn_capture_fallback(hwnd, reply);
                }
            }
            Err(StreamReadError::TooLarge(msg)) => {
                let _ = reply.send(Err(msg));
            }
            Err(StreamReadError::Failed(reason)) => {
                eprintln!("appkiln-runner CapturePreview stream read failed, falling back: {reason}");
                spawn_capture_fallback(hwnd, reply);
            }
        }
        Ok(())
    }));

    let call_res = unsafe {
        webview
            .webview()
            .CapturePreview(COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, &stream, &handler)
    };
    if let Err(err) = call_res {
        let _ = cancel_tx.try_send(());
        eprintln!("appkiln-runner CapturePreview invocation failed ({err}), falling back");
        if let Some(reply) = reply_slot.lock().ok().and_then(|mut g| g.take()) {
            spawn_capture_fallback(hwnd, reply);
        }
    }
}

struct BoundsDebouncer {
    tx: Option<mpsc::Sender<u64>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl BoundsDebouncer {
    fn new(proxy: EventLoopProxy<RunnerEvent>) -> Self {
        let (tx, rx) = mpsc::channel::<u64>();
        let handle = thread::Builder::new()
            .name("kiln-bounds-debounce".into())
            .spawn(move || {
                run_debounce_loop(rx, BOUNDS_DEBOUNCE, |ticket| {
                    let _ = proxy.send_event(RunnerEvent::BoundsDebounceTick(ticket));
                });
            })
            .ok();
        Self {
            tx: handle.as_ref().map(|_| tx),
            handle,
        }
    }

    fn schedule(&self, ticket: u64) {
        if let Some(tx) = self.tx.as_ref() {
            let _ = tx.send(ticket);
        }
    }

    fn stop(&mut self) {
        drop(self.tx.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_debounce_loop(rx: mpsc::Receiver<u64>, delay: Duration, mut on_fire: impl FnMut(u64)) {
    let mut pending: Option<u64> = None;
    loop {
        match pending {
            None => match rx.recv() {
                Ok(ticket) => pending = Some(ticket),
                Err(_) => break,
            },
            Some(ticket) => match rx.recv_timeout(delay) {
                Ok(newer) => pending = Some(newer),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    on_fire(ticket);
                    pending = None;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
        }
    }
}

fn teardown_resources(
    bounds_debouncer: &mut BoundsDebouncer,
    control_handle: &mut Option<ControlHandle>,
    webview: &mut Option<WebView>,
    window: &mut Option<Window>,
    web_context: &mut Option<WebContext>,
    watchdog_tx: &mut Option<mpsc::Sender<()>>,
) {
    bounds_debouncer.stop();
    // Drop WebView2 controller and WebContext before exiting so Chromium flushes localStorage cleanly.
    drop(webview.take());
    drop(window.take());
    drop(web_context.take());
    if let Some(mut handle) = control_handle.take() {
        handle.finish();
    }
    drop(watchdog_tx.take());
}

pub fn run(config: WebRunnerConfig) -> Result<(), String> {
    // Must be called BEFORE creating the EventLoop or any Win32 window.
    let _ = enable_per_monitor_v2_dpi();
    set_process_aumid(&config.app_id).map_err(|e| e.to_string())?;

    fs::create_dir_all(&config.user_data_dir).map_err(|e| {
        format!(
            "failed to create user data directory '{}': {e}",
            config.user_data_dir.display()
        )
    })?;

    let icon = match &config.icon_path {
        Some(path) => Some(load_window_icon(path)?),
        None => None,
    };

    let smoke_mode = config
        .smoke_script
        .clone()
        .zip(config.smoke_output.clone());
    let is_smoke = smoke_mode.is_some();

    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let nonce_json = serde_json::to_string(&nonce).map_err(|e| e.to_string())?;
    let init_script = render_bridge_script(&nonce, config.border_visible, config.border_width_px);

    let event_loop = EventLoopBuilder::<RunnerEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title(&config.title)
        .with_inner_size(LogicalSize::new(config.width, config.height))
        .with_visible(!is_smoke)
        .with_window_icon(icon)
        .build(&event_loop)
        .map_err(|e| format!("failed to create window: {e}"))?;
    let hwnd = window.hwnd() as usize;

    let (event_tx, event_rx) = event_channel();

    let mut web_context = WebContext::new(Some(config.user_data_dir.clone()));
    let additional_browser_args = format!(
        "{DEFAULT_BROWSER_ARGS} --proxy-pac-url={}",
        config.pac_url
    );

    let mut builder = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(&config.url)
        .with_visible(!is_smoke)
        .with_additional_browser_args(additional_browser_args)
        .with_initialization_script(init_script);

    let mut smoke_script_opt = None;
    let mut watchdog_tx_opt = None;
    let mut smoke_output_opt = None;

    if let Some((script, output_path)) = smoke_mode {
        smoke_script_opt = Some(script);
        smoke_output_opt = Some(output_path);

        let (tx, rx) = mpsc::channel::<()>();
        watchdog_tx_opt = Some(tx);
        thread::spawn(move || {
            if let Err(mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(SMOKE_TIMEOUT) {
                eprintln!(
                    "appkiln-runner smoke mode timed out after {}s",
                    SMOKE_TIMEOUT.as_secs()
                );
                std::process::exit(2);
            }
        });

        let page_loaded_once = Arc::new(AtomicBool::new(false));
        let load_proxy = proxy.clone();
        builder = builder.with_on_page_load_handler(move |event, url| {
            if matches!(event, PageLoadEvent::Finished)
                && !url.is_empty()
                && url != "about:blank"
                && !page_loaded_once.swap(true, Ordering::SeqCst)
            {
                let _ = load_proxy.send_event(RunnerEvent::PageLoaded);
            }
        });
    }

    let ipc_nonce = nonce.clone();
    let ipc_event_tx = event_tx.clone();
    let ipc_proxy = proxy.clone();
    let ipc_done = Arc::new(AtomicBool::new(false));
    builder = builder.with_ipc_handler(move |req| {
        match classify_bridge_message(req.body(), &ipc_nonce, smoke_output_opt.is_some()) {
            BridgeMessageDecision::Event(payload) => {
                let _ = ipc_event_tx.try_send(payload);
            }
            BridgeMessageDecision::PassThroughSmoke => {
                if let Some(output_path) = smoke_output_opt.as_ref() {
                    if ipc_done.swap(true, Ordering::SeqCst) {
                        return;
                    }
                    let result = write_smoke_output(output_path, req.body());
                    let _ = ipc_proxy.send_event(RunnerEvent::SmokeDone(result));
                }
            }
            BridgeMessageDecision::Ignore => {}
        }
    });

    let webview = builder
        .build(&window)
        .map_err(|e| format!("failed to build WebView2 instance: {e}"))?;
    watch_webview_container_destroy(&window, proxy.clone())?;

    let cmd_proxy = proxy.clone();
    let dispatcher = Arc::new(move |cmd: RunnerCommand| {
        let _ = cmd_proxy.send_event(RunnerEvent::Command(cmd));
    });
    let control_handle = ControlHandle::start(
        config.app_id.clone(),
        std::process::id(),
        hwnd,
        WindowMode::Web,
        config.daemon_pipe.clone(),
        dispatcher,
        event_tx,
        event_rx,
    )?;

    let bounds_gen = Arc::new(AtomicU64::new(0));
    let mut bounds_debouncer = BoundsDebouncer::new(proxy.clone());
    let mut control_handle = Some(control_handle);
    let mut webview = Some(webview);
    let mut window = Some(window);
    let mut web_context = Some(web_context);
    let mut watchdog_tx = watchdog_tx_opt;
    let mut exiting = false;

    event_loop.run(move |event, _, control_flow| {
        if !exiting {
            *control_flow = ControlFlow::Wait;
        }

        match event {
            Event::UserEvent(RunnerEvent::PageLoaded) => {
                if let (Some(wv), Some(script)) = (webview.as_ref(), smoke_script_opt.take()) {
                    if let Err(err) = wv.evaluate_script(&script) {
                        eprintln!("failed to evaluate smoke script: {err}");
                        if let Some(handle) = control_handle.as_ref() {
                            handle.emit_event(RunnerEventPayload::WindowClosed);
                        }
                        exiting = true;
                        teardown_resources(
                            &mut bounds_debouncer,
                            &mut control_handle,
                            &mut webview,
                            &mut window,
                            &mut web_context,
                            &mut watchdog_tx,
                        );
                        *control_flow = ControlFlow::ExitWithCode(1);
                    }
                }
            }
            Event::UserEvent(RunnerEvent::SmokeDone(result)) => {
                let code = match result {
                    Ok(()) => 0,
                    Err(err) => {
                        eprintln!("{err}");
                        1
                    }
                };
                if let Some(handle) = control_handle.as_ref() {
                    handle.emit_event(RunnerEventPayload::WindowClosed);
                }
                exiting = true;
                teardown_resources(
                    &mut bounds_debouncer,
                    &mut control_handle,
                    &mut webview,
                    &mut window,
                    &mut web_context,
                    &mut watchdog_tx,
                );
                *control_flow = ControlFlow::ExitWithCode(code);
            }
            Event::UserEvent(RunnerEvent::Command(cmd)) => match cmd {
                RunnerCommand::CapturePreview { reply } => {
                    if let Some(wv) = webview.as_ref() {
                        capture_webview_preview(wv, hwnd, reply);
                    } else {
                        let _ = reply.send(Err("webview is no longer available".into()));
                    }
                }
                RunnerCommand::SetPickMode { enabled, reply } => {
                    if let Some(wv) = webview.as_ref() {
                        let js = format!(
                            "window.__kilnApplyCmd && window.__kilnApplyCmd({nonce_json}, {{\"type\":\"set_pick_mode\",\"enabled\":{enabled}}});"
                        );
                        let res = wv.evaluate_script(&js).map_err(|e| e.to_string());
                        let _ = reply.send(res);
                    } else {
                        let _ = reply.send(Err("webview is no longer available".into()));
                    }
                }
                RunnerCommand::SetBorderStyle { style, reply } => {
                    let clamped = style.clamped();
                    if let Some(wv) = webview.as_ref() {
                        let js = format!(
                            "window.__kilnApplyCmd && window.__kilnApplyCmd({nonce_json}, {{\"type\":\"set_border_style\",\"visible\":{},\"width_px\":{}}});",
                            clamped.visible, clamped.width_px
                        );
                        let res = wv.evaluate_script(&js).map_err(|e| e.to_string());
                        let _ = reply.send(res);
                    } else {
                        let _ = reply.send(Err("webview is no longer available".into()));
                    }
                }
                RunnerCommand::GetWindowBounds { reply } => {
                    let _ = reply.send(query_window_bounds(hwnd));
                }
                RunnerCommand::FocusWindow { reply } => {
                    if let Some(win) = window.as_ref() {
                        win.set_minimized(false);
                        win.set_focus();
                        unsafe {
                            let _ = SetForegroundWindow(HWND(hwnd as *mut core::ffi::c_void));
                        }
                        let _ = reply.send(Ok(()));
                    } else {
                        let _ = reply.send(Err("window is no longer available".into()));
                    }
                }
                RunnerCommand::ReloadPage { reply } => {
                    if let Some(wv) = webview.as_ref() {
                        let res = unsafe { wv.webview().Reload() }.map_err(|e| e.to_string());
                        let _ = reply.send(res);
                    } else {
                        let _ = reply.send(Err("webview is no longer available".into()));
                    }
                }
                RunnerCommand::Shutdown { reply } => {
                    if let Some(handle) = control_handle.as_ref() {
                        handle.emit_event(RunnerEventPayload::WindowClosed);
                    }
                    let _ = reply.send(Ok(()));
                    exiting = true;
                    teardown_resources(
                        &mut bounds_debouncer,
                        &mut control_handle,
                        &mut webview,
                        &mut window,
                        &mut web_context,
                        &mut watchdog_tx,
                    );
                    *control_flow = ControlFlow::ExitWithCode(0);
                }
            },
            Event::UserEvent(RunnerEvent::BoundsDebounceTick(ticket)) => {
                if !exiting && bounds_gen.load(Ordering::SeqCst) == ticket {
                    if let (Some(handle), Ok(bounds)) =
                        (control_handle.as_ref(), query_window_bounds(hwnd))
                    {
                        handle.emit_event(RunnerEventPayload::BoundsChanged { bounds });
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Moved(_) | WindowEvent::Resized(_),
                ..
            } => {
                if !exiting {
                    let ticket = bounds_gen.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
                    bounds_debouncer.schedule(ticket);
                }
            }
            Event::UserEvent(RunnerEvent::CloseRequested)
            | Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if !exiting {
                    if let Some(handle) = control_handle.as_ref() {
                        handle.emit_event(RunnerEventPayload::WindowClosed);
                    }
                    exiting = true;
                    teardown_resources(
                        &mut bounds_debouncer,
                        &mut control_handle,
                        &mut webview,
                        &mut window,
                        &mut web_context,
                        &mut watchdog_tx,
                    );
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Destroyed,
                ..
            } => {
                if !exiting {
                    if let Some(handle) = control_handle.as_ref() {
                        handle.emit_event(RunnerEventPayload::WindowClosed);
                    }
                    exiting = true;
                    teardown_resources(
                        &mut bounds_debouncer,
                        &mut control_handle,
                        &mut webview,
                        &mut window,
                        &mut web_context,
                        &mut watchdog_tx,
                    );
                    *control_flow = ControlFlow::Exit;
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
    fn debounce_loop_coalesces_burst_and_exits_on_sender_drop() {
        let (tx, rx) = mpsc::channel::<u64>();
        let (fired_tx, fired_rx) = mpsc::channel::<u64>();
        let worker = thread::spawn(move || {
            run_debounce_loop(rx, Duration::from_millis(40), |ticket| {
                let _ = fired_tx.send(ticket);
            });
        });

        for ticket in 1..=5 {
            tx.send(ticket).unwrap();
            thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(fired_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 5);
        assert!(matches!(
            fired_rx.recv_timeout(Duration::from_millis(80)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));

        drop(tx);
        worker.join().unwrap();
    }
}
