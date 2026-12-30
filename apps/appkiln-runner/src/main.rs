#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use kiln_window::{
    set_process_aumid, WebRunnerConfig, DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH,
};
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::platform::windows::WindowExtWindows;
use tao::window::{Icon, Window, WindowBuilder};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, WM_DESTROY, WM_USER};
use wry::{PageLoadEvent, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows};

const DEFAULT_BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection";
const SMOKE_TIMEOUT: Duration = Duration::from_secs(15);
const WEBVIEW_CLOSE_SUBCLASS_ID: usize = (WM_USER + 0x201) as usize;

#[derive(Debug)]
enum RunnerEvent {
    PageLoaded,
    SmokeDone(Result<(), String>),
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

fn next_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_args() -> Result<Option<WebRunnerConfig>, String> {
    let mut args = std::env::args().skip(1);
    let mut mode: Option<String> = None;
    let mut app_id: Option<String> = None;
    let mut title: Option<String> = None;
    let mut url: Option<String> = None;
    let mut user_data_dir: Option<PathBuf> = None;
    let mut pac_url: Option<String> = None;
    let mut icon_path: Option<PathBuf> = None;
    let mut width = DEFAULT_WINDOW_WIDTH;
    let mut height = DEFAULT_WINDOW_HEIGHT;
    let mut smoke_script: Option<String> = None;
    let mut smoke_output: Option<PathBuf> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mode" => mode = Some(next_value(&mut args, "--mode")?),
            "--app-id" => app_id = Some(next_value(&mut args, "--app-id")?),
            "--title" => title = Some(next_value(&mut args, "--title")?),
            "--url" => url = Some(next_value(&mut args, "--url")?),
            "--user-data-dir" => {
                user_data_dir = Some(PathBuf::from(next_value(&mut args, "--user-data-dir")?));
            }
            "--pac-url" => pac_url = Some(next_value(&mut args, "--pac-url")?),
            "--icon" => icon_path = Some(PathBuf::from(next_value(&mut args, "--icon")?)),
            "--width" => {
                let raw = next_value(&mut args, "--width")?;
                width = raw
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --width value: {raw}"))?;
            }
            "--height" => {
                let raw = next_value(&mut args, "--height")?;
                height = raw
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --height value: {raw}"))?;
            }
            "--smoke-script" => smoke_script = Some(next_value(&mut args, "--smoke-script")?),
            "--smoke-output" => {
                smoke_output = Some(PathBuf::from(next_value(&mut args, "--smoke-output")?));
            }
            "--help" | "-h" => {
                println!(
                    "Usage: appkiln-runner --mode web --app-id <id> --title <title> --url <url> --user-data-dir <dir> --pac-url <pac> [--icon <ico>] [--width <px>] [--height <px>] [--smoke-script <js> --smoke-output <file>]"
                );
                return Ok(None);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let mode = mode.ok_or_else(|| "missing required argument --mode".to_string())?;
    if mode != "web" {
        return Err(format!("unsupported --mode value '{mode}'; expected 'web'"));
    }

    let config = WebRunnerConfig {
        app_id: app_id.ok_or_else(|| "missing required argument --app-id".to_string())?,
        title: title.ok_or_else(|| "missing required argument --title".to_string())?,
        url: url.ok_or_else(|| "missing required argument --url".to_string())?,
        user_data_dir: user_data_dir
            .ok_or_else(|| "missing required argument --user-data-dir".to_string())?,
        pac_url: pac_url.ok_or_else(|| "missing required argument --pac-url".to_string())?,
        icon_path,
        width,
        height,
        smoke_script,
        smoke_output,
        daemon_pipe: None,
        border_width_px: kiln_window::DEFAULT_BORDER_WIDTH_PX,
        border_visible: true,
    };
    config.validate().map_err(|e| e.to_string())?;
    Ok(Some(config))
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
    fs::write(path, payload).map_err(|e| {
        format!(
            "failed to write smoke output '{}': {e}",
            path.display()
        )
    })
}

fn teardown_resources(
    webview: &mut Option<WebView>,
    window: &mut Option<Window>,
    web_context: &mut Option<WebContext>,
    watchdog_tx: &mut Option<mpsc::Sender<()>>,
) {
    // Drop WebView2 controller and WebContext before exiting so Chromium flushes localStorage cleanly.
    drop(webview.take());
    drop(window.take());
    drop(web_context.take());
    drop(watchdog_tx.take());
}

fn run(config: WebRunnerConfig) -> Result<(), String> {
    // Must be called BEFORE creating the EventLoop or any Win32 window.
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

    let event_loop = EventLoopBuilder::<RunnerEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title(&config.title)
        .with_inner_size(LogicalSize::new(config.width, config.height))
        .with_visible(!is_smoke)
        .with_window_icon(icon)
        .build(&event_loop)
        .map_err(|e| format!("failed to create window: {e}"))?;

    let mut web_context = WebContext::new(Some(config.user_data_dir.clone()));
    let additional_browser_args = format!(
        "{DEFAULT_BROWSER_ARGS} --proxy-pac-url={}",
        config.pac_url
    );

    let mut builder = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(&config.url)
        .with_visible(!is_smoke)
        .with_additional_browser_args(additional_browser_args);

    let mut smoke_script_opt = None;
    let mut watchdog_tx_opt = None;

    if let Some((script, output_path)) = smoke_mode {
        smoke_script_opt = Some(script);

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

        let ipc_done = Arc::new(AtomicBool::new(false));
        let ipc_proxy = proxy.clone();
        builder = builder.with_ipc_handler(move |req| {
            if ipc_done.swap(true, Ordering::SeqCst) {
                return;
            }
            let result = write_smoke_output(&output_path, req.body());
            let _ = ipc_proxy.send_event(RunnerEvent::SmokeDone(result));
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

    let webview = builder
        .build(&window)
        .map_err(|e| format!("failed to build WebView2 instance: {e}"))?;
    watch_webview_container_destroy(&window, proxy.clone())?;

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
                        exiting = true;
                        teardown_resources(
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
                exiting = true;
                teardown_resources(
                    &mut webview,
                    &mut window,
                    &mut web_context,
                    &mut watchdog_tx,
                );
                *control_flow = ControlFlow::ExitWithCode(code);
            }
            Event::UserEvent(RunnerEvent::CloseRequested)
            | Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                teardown_resources(
                    &mut webview,
                    &mut window,
                    &mut web_context,
                    &mut watchdog_tx,
                );
                if !exiting {
                    exiting = true;
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Destroyed,
                ..
            } => {
                teardown_resources(
                    &mut webview,
                    &mut window,
                    &mut web_context,
                    &mut watchdog_tx,
                );
                if !exiting {
                    exiting = true;
                    *control_flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    });
}

fn main() {
    let config = match parse_args() {
        Ok(Some(cfg)) => cfg,
        Ok(None) => return,
        Err(err) => {
            eprintln!("appkiln-runner error: {err}");
            std::process::exit(1);
        }
    };

    if let Err(err) = run(config) {
        eprintln!("appkiln-runner error: {err}");
        std::process::exit(1);
    }
}
