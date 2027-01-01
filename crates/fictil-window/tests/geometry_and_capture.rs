use fictil_window::{
    apply_tiled_target_rect, capture_window_placement, capture_window_png, compute_auto_tile_pair,
    compute_companion_dock_rect, enable_per_monitor_v2_dpi, find_top_level_window_for_pids,
    get_extended_frame_bounds, get_monitor_work_area, get_window_dpi, is_rect_within_tolerance,
    is_window_maximized, restore_window_placement_if_unmoved, BorderStyle, BrowserErrorEntry,
    BrowserErrorKind, CaptureSource, DockSide, ElementRect, NativeWindowTracker,
    OverlayRunnerConfig, PickedElementInfo, RectPx, RunnerEventPayload, WebRunnerConfig,
    WindowBoundsSnapshot, WindowMode, WindowTrackerEvent, AUTO_TILE_RESTORE_TOLERANCE_PX,
    MAX_BORDER_WIDTH_PX,
};
use std::collections::BTreeMap;
use std::process::Command;
use std::sync::{mpsc, Arc, RwLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, UpdateWindow,
    PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    PostMessageW, PostQuitMessage, RegisterClassW, SetWindowPos, ShowWindow, TranslateMessage,
    UnregisterClassW, CW_USEDEFAULT, MSG, SWP_NOACTIVATE, SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE,
    SW_RESTORE, SW_SHOW, WM_CLOSE, WM_DESTROY, WM_PAINT, WNDCLASSW, WS_EX_APPWINDOW,
    WS_OVERLAPPEDWINDOW,
};

#[test]
fn dock_rect_prefers_right_then_flips_left_then_floats_right_on_narrow_screen() {
    let work = RectPx {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    // Fits on right
    let right_case = compute_companion_dock_rect(
        RectPx {
            left: 100,
            top: 80,
            right: 1100,
            bottom: 880,
        },
        work,
        420,
        8,
    );
    assert_eq!(right_case.side, DockSide::Right);
    assert_eq!(right_case.rect.left, 1108);
    assert_eq!(right_case.rect.right, 1528);
    assert_eq!(right_case.rect.top, 80);
    assert_eq!(right_case.rect.bottom, 880);

    // Near right edge -> auto-flips left
    let left_case = compute_companion_dock_rect(
        RectPx {
            left: 700,
            top: 50,
            right: 1850,
            bottom: 900,
        },
        work,
        420,
        8,
    );
    assert_eq!(left_case.side, DockSide::Left);
    assert_eq!(left_case.rect.right, 692);
    assert_eq!(left_case.rect.left, 272);

    // Maximized window -> floats on right edge of work area
    let float_case = compute_companion_dock_rect(
        RectPx {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        },
        work,
        420,
        8,
    );
    assert_eq!(float_case.side, DockSide::FloatRight);
    assert_eq!(float_case.rect.right, 1920);
    assert_eq!(float_case.rect.left, 1500);
}

#[test]
fn dock_rect_handles_negative_multimonitor_coords_and_150_dpi_scaled_widths() {
    // Secondary monitor to the left of primary at 150% DPI (physical pixels: -1920..0)
    let left_mon = RectPx {
        left: -1920,
        top: 0,
        right: 0,
        bottom: 1080,
    };
    let companion_w_150 = 600; // 400 logical * 1.5
    let docked = compute_companion_dock_rect(
        RectPx {
            left: -1800,
            top: 100,
            right: -800,
            bottom: 980,
        },
        left_mon,
        companion_w_150,
        12,
    );
    assert_eq!(docked.side, DockSide::Right);
    assert_eq!(docked.rect.left, -788);
    assert_eq!(docked.rect.right, -188);
    assert!(docked.rect.right <= left_mon.right);
    assert!(docked.rect.left >= left_mon.left);

    // Vertical clamping when target extends past monitor top/bottom
    let clamped = compute_companion_dock_rect(
        RectPx {
            left: -1700,
            top: -40,
            right: -900,
            bottom: 1200,
        },
        left_mon,
        companion_w_150,
        12,
    );
    assert_eq!(clamped.rect.top, 0);
    assert_eq!(clamped.rect.bottom, 1080);
}

#[test]
fn auto_tile_pair_skips_when_magnetic_dock_fits_and_tiles_maximized_or_wide_windows() {
    let work = RectPx {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };

    // Unmaximized target with plenty of right/left space keeps pure magnetic docking.
    let fits_right = RectPx {
        left: 100,
        top: 80,
        right: 1100,
        bottom: 880,
    };
    assert_eq!(compute_auto_tile_pair(fits_right, work, false, 420, 8, 96), None);

    let fits_left = RectPx {
        left: 700,
        top: 80,
        right: 1850,
        bottom: 880,
    };
    assert_eq!(compute_auto_tile_pair(fits_left, work, false, 420, 8, 96), None);

    // Maximized window triggers auto-tile with 8dp outer margin & companion clamped to <= 460dp.
    let plan = compute_auto_tile_pair(work, work, true, 420, 8, 96)
        .expect("maximized window should auto-tile on 1920x1040");
    assert_eq!(plan.target_rect.left, 8);
    assert_eq!(plan.target_rect.top, 8);
    assert_eq!(plan.target_rect.bottom, 1032);
    assert_eq!(plan.companion_rect.width(), 460);
    assert_eq!(plan.companion_rect.left, plan.target_rect.right + 8);
    assert_eq!(plan.companion_rect.right, 1912);
    assert_eq!(plan.companion_rect.top, 8);
    assert_eq!(plan.companion_rect.bottom, 1032);

    // Wide unmaximized window where neither side fits also triggers auto-tile.
    let wide = RectPx {
        left: 120,
        top: 60,
        right: 1750,
        bottom: 940,
    };
    let wide_plan = compute_auto_tile_pair(wide, work, false, 420, 8, 96)
        .expect("wide window blocking both sides should auto-tile");
    assert_eq!(wide_plan, plan);

    // 1366x768 @ 96 DPI gives ~34% companion (459px) and ~66% target (883px).
    let laptop = RectPx {
        left: 0,
        top: 0,
        right: 1366,
        bottom: 728,
    };
    let laptop_plan = compute_auto_tile_pair(laptop, laptop, true, 420, 8, 96)
        .expect("1366px laptop screen should auto-tile");
    assert_eq!(laptop_plan.companion_rect.width(), 459);
    assert_eq!(laptop_plan.target_rect.width(), 883);
    assert_eq!(
        laptop_plan.target_rect.right + 8,
        laptop_plan.companion_rect.left
    );

    // Negative multi-monitor coordinates at 150% DPI (1920px wide = 1280dp).
    let left_mon = RectPx {
        left: -1920,
        top: 0,
        right: 0,
        bottom: 1080,
    };
    let dpi150 = compute_auto_tile_pair(left_mon, left_mon, true, 630, 12, 144)
        .expect("1920px @ 150% DPI should auto-tile");
    assert_eq!(dpi150.target_rect.left, -1908);
    assert_eq!(dpi150.companion_rect.right, -12);
    assert_eq!(dpi150.companion_rect.left, dpi150.target_rect.right + 12);
    assert!(dpi150.target_rect.width() >= 720); // 480dp * 1.5
    assert!(dpi150.companion_rect.width() >= 510); // 340dp * 1.5

    // Narrow monitor (< 480dp + 340dp + gap + 2*margin) returns None to avoid squishing target.
    let narrow = RectPx {
        left: 0,
        top: 0,
        right: 800,
        bottom: 600,
    };
    assert_eq!(compute_auto_tile_pair(narrow, narrow, true, 420, 8, 96), None);

    // Tolerance check validates +/- 24px threshold.
    assert!(is_rect_within_tolerance(
        RectPx {
            left: 32,
            top: 8,
            right: 1468,
            bottom: 1032,
        },
        plan.target_rect,
        AUTO_TILE_RESTORE_TOLERANCE_PX
    ));
    assert!(!is_rect_within_tolerance(
        RectPx {
            left: 33,
            top: 8,
            right: 1469,
            bottom: 1032,
        },
        plan.target_rect,
        AUTO_TILE_RESTORE_TOLERANCE_PX
    ));
}

#[test]
fn win32_auto_tile_apply_and_safe_restore_honors_maximized_and_user_drag() {
    let _serial = WIN32_WINDOW_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _ = enable_per_monitor_v2_dpi();
    let win = TestWindow::spawn("Fictil AutoTile Test");
    let hwnd_raw = HWND(win.hwnd as *mut std::ffi::c_void);

    // 1. Maximize the test window, capture placement, tile to left half, then restore to maximized.
    unsafe {
        let _ = ShowWindow(hwnd_raw, SW_MAXIMIZE);
    }
    std::thread::sleep(Duration::from_millis(80));
    assert!(is_window_maximized(win.hwnd));

    let work = get_monitor_work_area(win.hwnd).unwrap();
    let dpi = get_window_dpi(win.hwnd);
    let max_bounds = get_extended_frame_bounds(win.hwnd).unwrap();
    let plan = compute_auto_tile_pair(max_bounds, work, true, 420, 8, dpi)
        .expect("real monitor should have room for auto-tile");

    let mut saved = capture_window_placement(win.hwnd).expect("capture placement");
    let settled = apply_tiled_target_rect(saved.hwnd, saved.pid, plan.target_rect)
        .expect("apply tiled rect");
    saved.tiled_target_rect = settled;
    std::thread::sleep(Duration::from_millis(80));

    assert!(
        !is_window_maximized(win.hwnd),
        "tiled window should be gently restored from maximized"
    );
    let after_tile = get_extended_frame_bounds(win.hwnd).unwrap();
    assert!(
        is_rect_within_tolerance(after_tile, plan.target_rect, AUTO_TILE_RESTORE_TOLERANCE_PX),
        "expected tiled bounds near {:?}, got {:?}",
        plan.target_rect,
        after_tile
    );

    assert!(
        restore_window_placement_if_unmoved(&saved, AUTO_TILE_RESTORE_TOLERANCE_PX),
        "unmoved window should restore to original placement"
    );
    std::thread::sleep(Duration::from_millis(80));
    assert!(
        is_window_maximized(win.hwnd),
        "originally maximized window should restore back to maximized"
    );

    // 2. Tile again, simulate user dragging window away (> 24px), verify restore is skipped.
    let mut saved_drag = capture_window_placement(win.hwnd).expect("capture placement 2");
    let settled2 = apply_tiled_target_rect(saved_drag.hwnd, saved_drag.pid, plan.target_rect)
        .expect("apply tiled rect 2");
    saved_drag.tiled_target_rect = settled2;
    std::thread::sleep(Duration::from_millis(60));

    unsafe {
        let _ = SetWindowPos(
            hwnd_raw,
            None,
            settled2.left + 80,
            settled2.top + 60,
            settled2.width().max(320),
            settled2.height().max(240),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    std::thread::sleep(Duration::from_millis(60));

    assert!(
        !restore_window_placement_if_unmoved(&saved_drag, AUTO_TILE_RESTORE_TOLERANCE_PX),
        "manually moved window must not be snapped back"
    );
    assert!(
        !is_window_maximized(win.hwnd),
        "manually moved window must remain unmaximized"
    );

    win.close();
}

#[test]
fn overlay_and_web_runner_configs_validate_and_serialize_cli_args() {
    let overlay = OverlayRunnerConfig {
        app_id: "demo1234".into(),
        target_hwnd: 0x1234,
        daemon_pipe: Some(r"\\.\pipe\fictild-test".into()),
        border_width_px: 2,
        border_visible: true,
    };
    overlay.validate().unwrap();
    let args = overlay.to_cli_args();
    assert!(args.windows(2).any(|w| w == ["--mode", "overlay"]));
    assert!(args
        .windows(2)
        .any(|w| w == ["--target-hwnd", &0x1234usize.to_string()]));
    assert!(args
        .windows(2)
        .any(|w| w == ["--pipe", r"\\.\pipe\fictild-test"]));

    let bad = OverlayRunnerConfig {
        target_hwnd: 0,
        ..overlay.clone()
    };
    assert!(bad.validate().is_err());

    let max_border = OverlayRunnerConfig {
        border_width_px: MAX_BORDER_WIDTH_PX,
        ..overlay.clone()
    };
    max_border.validate().unwrap();

    let bad_border = OverlayRunnerConfig {
        border_width_px: MAX_BORDER_WIDTH_PX + 1,
        ..overlay
    };
    assert!(bad_border.validate().is_err());

    let mut web = WebRunnerConfig::new(
        "demo1234",
        "Demo",
        "http://demo1234.fictil.local/",
        "C:\\tmp".into(),
        "http://127.0.0.1:9999/pac.js",
    );
    assert_eq!(web.daemon_pipe, None);
    assert_eq!(web.border_width_px, 2);
    assert!(web.border_visible);
    assert_eq!(BorderStyle::default().width_px, 2);
    assert!(BorderStyle::default().visible);

    let default_args = web.to_cli_args();
    assert!(!default_args.iter().any(|a| a == "--pipe"));
    assert!(!default_args.iter().any(|a| a == "--border-width"));
    assert!(!default_args.iter().any(|a| a == "--border-visible"));

    web.daemon_pipe = Some(r"\\.\pipe\fictild-web".into());
    web.border_width_px = MAX_BORDER_WIDTH_PX;
    web.border_visible = false;
    web.validate().unwrap();
    let custom_args = web.to_cli_args();
    assert!(custom_args
        .windows(2)
        .any(|w| w == ["--pipe", r"\\.\pipe\fictild-web"]));
    assert!(custom_args
        .windows(2)
        .any(|w| w == ["--border-width", &MAX_BORDER_WIDTH_PX.to_string()]));
    assert!(custom_args
        .windows(2)
        .any(|w| w == ["--border-visible", "false"]));

    // Explicit serde wire contract for CaptureSource::WebView2 and RunnerEventPayload.
    let src_json = serde_json::to_string(&CaptureSource::WebView2).unwrap();
    assert_eq!(src_json, "\"webview2\"");

    let evt = RunnerEventPayload::ElementPicked {
        element: PickedElementInfo {
            selector: "#save".into(),
            tag_name: "button".into(),
            text: "Save".into(),
            rect: ElementRect {
                x: 10.0,
                y: 20.0,
                width: 80.0,
                height: 32.0,
            },
            computed_style: BTreeMap::from([("color".into(), "rgb(0, 0, 0)".into())]),
            framework_hint: None,
            page_url: Some("http://demo1234.fictil.local/".into()),
        },
    };
    let evt_val = serde_json::to_value(&evt).unwrap();
    assert_eq!(evt_val["event"], "element_picked");

    let err_evt = RunnerEventPayload::BrowserError {
        entry: BrowserErrorEntry {
            kind: BrowserErrorKind::NetworkError,
            message: "HTTP 500".into(),
            source: None,
            status: Some(500),
            timestamp_ms: 1234,
        },
    };
    let err_val = serde_json::to_value(&err_evt).unwrap();
    assert_eq!(err_val["event"], "browser_error");
    assert_eq!(err_val["entry"]["kind"], "network_error");

    let bounds_evt = RunnerEventPayload::BoundsChanged {
        bounds: WindowBoundsSnapshot {
            hwnd: 42,
            rect: RectPx {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            },
            work_area: RectPx {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
            dpi: 96,
            visible: true,
            minimized: false,
            mode: WindowMode::Web,
        },
    };
    assert_eq!(
        serde_json::to_value(&bounds_evt).unwrap()["event"],
        "bounds_changed"
    );
}

static PAINT_SIGNAL: std::sync::OnceLock<std::sync::atomic::AtomicBool> = std::sync::OnceLock::new();
static WIN32_WINDOW_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

unsafe extern "system" fn test_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.is_invalid() {
                // Terracotta #B84A27 in BGR COLORREF (0x00274AB8).
                let brush = CreateSolidBrush(COLORREF(0x0027_4AB8));
                let rect = RECT {
                    left: ps.rcPaint.left,
                    top: ps.rcPaint.top,
                    right: ps.rcPaint.right,
                    bottom: ps.rcPaint.bottom,
                };
                let _ = FillRect(hdc, &rect, brush);
                let _ = DeleteObject(brush);
            }
            let _ = EndPaint(hwnd, &ps);
            if let Some(flag) = PAINT_SIGNAL.get() {
                flag.store(true, std::sync::atomic::Ordering::Release);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct TestWindow {
    hwnd: usize,
    join: Option<std::thread::JoinHandle<()>>,
}

impl TestWindow {
    fn spawn(title: &str) -> Self {
        let painted = PAINT_SIGNAL.get_or_init(|| std::sync::atomic::AtomicBool::new(false));
        painted.store(false, std::sync::atomic::Ordering::Release);
        let (tx, rx) = mpsc::sync_channel::<Result<usize, String>>(1);
        let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let class_name = format!(
            "FictilTestWin_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let class_wide: Vec<u16> = class_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let join = std::thread::spawn(move || unsafe {
            let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(test_wnd_proc),
                hInstance: hinstance,
                lpszClassName: windows::core::PCWSTR(class_wide.as_ptr()),
                ..Default::default()
            };
            let atom = RegisterClassW(&wc);
            if atom == 0 {
                let _ = tx.send(Err("RegisterClassW failed".into()));
                return;
            }
            let hwnd = match CreateWindowExW(
                WS_EX_APPWINDOW,
                windows::core::PCWSTR(class_wide.as_ptr()),
                windows::core::PCWSTR(title_wide.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                320,
                240,
                None,
                None,
                hinstance,
                None,
            ) {
                Ok(h) => h,
                Err(e) => {
                    let _ = UnregisterClassW(windows::core::PCWSTR(class_wide.as_ptr()), hinstance);
                    let _ = tx.send(Err(format!("CreateWindowExW failed: {e}")));
                    return;
                }
            };
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = InvalidateRect(hwnd, None, true);
            let _ = UpdateWindow(hwnd);
            let _ = tx.send(Ok(hwnd.0 as usize));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = UnregisterClassW(windows::core::PCWSTR(class_wide.as_ptr()), hinstance);
        });

        let hwnd = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !painted.load(std::sync::atomic::Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
        Self {
            hwnd,
            join: Some(join),
        }
    }

    fn close(mut self) {
        self.close_inner();
    }

    fn close_inner(&mut self) {
        if let Some(join) = self.join.take() {
            unsafe {
                let _ = PostMessageW(
                    HWND(self.hwnd as *mut std::ffi::c_void),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            let _ = join.join();
        }
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        self.close_inner();
    }
}

#[test]
fn win32_bounds_and_png_capture_work_on_real_window() {
    let _serial = WIN32_WINDOW_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _ = enable_per_monitor_v2_dpi();
    let win = TestWindow::spawn("Fictil Capture Test");

    let bounds = get_extended_frame_bounds(win.hwnd).unwrap();
    assert!(bounds.is_valid(), "expected valid bounds, got {bounds:?}");
    assert!(bounds.width() >= 100, "width too small: {bounds:?}");
    assert!(bounds.height() >= 100, "height too small: {bounds:?}");

    let work_area = get_monitor_work_area(win.hwnd).unwrap();
    assert!(work_area.is_valid(), "invalid work_area: {work_area:?}");
    assert!(get_window_dpi(win.hwnd) >= 96);

    let capture = capture_window_png(win.hwnd).unwrap();
    assert_eq!(
        capture.source,
        CaptureSource::WindowsGraphicsCapture,
        "expected WGC primary capture path on Windows desktop, got {:?}",
        capture.source
    );
    assert!(
        capture.png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "invalid PNG header"
    );
    assert!(
        capture.width >= 100 && capture.height >= 100,
        "unexpected capture dimensions: {}x{}",
        capture.width,
        capture.height
    );
    assert!(capture.png_bytes.len() <= 8 * 1024 * 1024);

    // Decode full PNG payload and verify dimensions and terracotta client pixels (#B84A27).
    let decoder = png::Decoder::new(std::io::Cursor::new(&capture.png_bytes));
    let mut reader = decoder.read_info().unwrap();
    assert_eq!(reader.info().width, capture.width);
    assert_eq!(reader.info().height, capture.height);
    assert_eq!(reader.info().color_type, png::ColorType::Rgba);
    let mut decoded = vec![0u8; reader.output_buffer_size().unwrap()];
    let frame_info = reader.next_frame(&mut decoded).unwrap();
    let pixels = &decoded[..frame_info.buffer_size()];
    let terracotta_pixels = pixels
        .chunks_exact(4)
        .filter(|px| {
            px[0].abs_diff(0xB8) <= 8
                && px[1].abs_diff(0x4A) <= 8
                && px[2].abs_diff(0x27) <= 8
                && px[3] > 200
        })
        .count();
    assert!(
        terracotta_pixels >= 1000,
        "expected substantial terracotta painted area in decoded PNG, found only {terracotta_pixels} pixels"
    );

    let found = find_top_level_window_for_pids(&[std::process::id()]);
    assert_eq!(found, Some(win.hwnd), "expected to find test window HWND");

    win.close();
}

#[test]
fn native_window_tracker_child_helper() {
    // Only executed when spawned as a cross-process target by
    // `native_window_tracker_emits_events_and_stops_cleanly`.
    if std::env::var_os("FICTIL_TRACKER_CHILD").is_none() {
        return;
    }
    let _ = enable_per_monitor_v2_dpi();
    let win = TestWindow::spawn("Fictil Tracker Child");
    println!("HWND={}", win.hwnd);
    let _ = std::io::Write::flush(&mut std::io::stdout());

    // Wait for parent command lines: "minimize", "restore", "quit".
    let stdin = std::io::stdin();
    let mut line = String::new();
    loop {
        line.clear();
        if stdin.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        match line.trim() {
            "minimize" => unsafe {
                let _ = ShowWindow(HWND(win.hwnd as *mut std::ffi::c_void), SW_MINIMIZE);
            },
            "restore" => unsafe {
                let _ = ShowWindow(HWND(win.hwnd as *mut std::ffi::c_void), SW_RESTORE);
            },
            "quit" => break,
            _ => {}
        }
    }
    win.close();
}

#[test]
fn native_window_tracker_emits_events_and_stops_cleanly() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args(["--exact", "native_window_tracker_child_helper", "--nocapture"])
        .env("FICTIL_TRACKER_CHILD", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let child_hwnd = loop {
        line.clear();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "child exited before reporting HWND");
        if let Some(rest) = line.trim().strip_prefix("HWND=") {
            break rest.parse::<usize>().unwrap();
        }
    };

    // 1. Test start_for_hwnd emits events and shuts down cleanly.
    let (evt_tx, evt_rx) = mpsc::channel::<WindowTrackerEvent>();
    let tx_clone = evt_tx.clone();
    let tracker = NativeWindowTracker::start_for_hwnd(
        child_hwnd,
        Arc::new(move |evt| {
            let _ = tx_clone.send(evt);
        }),
    )
    .unwrap();

    // 2. Test start_for_pids attaches to the child process window.
    let (pid_tx, pid_rx) = mpsc::channel::<WindowTrackerEvent>();
    let pids = Arc::new(RwLock::new(vec![child.id()]));
    let pid_tracker = NativeWindowTracker::start_for_pids(
        pids,
        Arc::new(move |evt| {
            let _ = pid_tx.send(evt);
        }),
    )
    .unwrap();

    let attached_hwnd = pid_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(attached_hwnd, WindowTrackerEvent::Attached(child_hwnd));

    writeln!(stdin, "minimize").unwrap();
    stdin.flush().unwrap();

    let mut saw_min = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(evt) = evt_rx.recv_timeout(Duration::from_millis(100)) {
            if matches!(evt, WindowTrackerEvent::Minimized(h) if h == child_hwnd) {
                saw_min = true;
                break;
            }
        }
    }
    assert!(saw_min, "expected Minimized event from start_for_hwnd");

    writeln!(stdin, "restore").unwrap();
    stdin.flush().unwrap();

    let mut saw_restore = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(evt) = evt_rx.recv_timeout(Duration::from_millis(100)) {
            if matches!(evt, WindowTrackerEvent::Restored(h) if h == child_hwnd) {
                saw_restore = true;
                break;
            }
        }
    }
    assert!(saw_restore, "expected Restored event from start_for_hwnd");

    // Stop both trackers and confirm they return promptly without hanging.
    let stop_start = Instant::now();
    pid_tracker.stop();
    tracker.stop();
    assert!(stop_start.elapsed() < Duration::from_secs(3));

    let _ = writeln!(stdin, "quit");
    let _ = stdin.flush();
    let _ = child.wait();
}
