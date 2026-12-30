use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use kiln_ipc::{IpcClient, IpcServer, RpcError, RpcHandler};
use kiln_window::{get_extended_frame_bounds, RectPx};
use serde_json::{json, Value};
use std::ffi::c_void;
use std::mem::size_of;
use std::process::Stdio;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, TRUE, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, HBRUSH, HGDIOBJ};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows,
    GetClassNameW, GetForegroundWindow, GetMessageW, GetWindow, GetWindowLongPtrW,
    GetWindowThreadProcessId, IsWindowVisible, PostMessageW, PostQuitMessage, RegisterClassExW,
    SetForegroundWindow, SetWindowPos, ShowWindow, ShowWindowAsync, TranslateMessage,
    GWL_EXSTYLE, GW_HWNDPREV, HWND_TOP, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_MINIMIZE,
    SW_SHOW, WM_APP, WM_DESTROY, WM_LBUTTONUP, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const WM_TEST_DESTROY: u32 = WM_APP + 0x55;
const BORDER_CLASS_NAME: &str = "AppKilnOverlayBorder";
const EAR_TAB_CLASS_NAME: &str = "AppKilnOverlayEarTab";

struct ChildKillGuard(Option<Child>);

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.start_kill();
        }
    }
}

struct TargetWindowHandle {
    hwnd: usize,
    join: Option<JoinHandle<()>>,
}

impl TargetWindowHandle {
    fn spawn(title: &str, x: i32, y: i32, w: i32, h: i32, color: u32) -> Self {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<usize>(1);
        let title_owned = title.to_string();
        let join = thread::Builder::new()
            .name("test-overlay-target".into())
            .spawn(move || {
                let hinstance = unsafe { GetModuleHandleW(None).unwrap() };
                let class_name = w!("AppKilnOverlayTestTarget");
                let brush: HBRUSH = unsafe { CreateSolidBrush(COLORREF(color)) };

                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(test_target_wnd_proc),
                    hInstance: hinstance.into(),
                    hbrBackground: brush,
                    lpszClassName: class_name,
                    ..Default::default()
                };
                unsafe {
                    let _ = RegisterClassExW(&wc);
                }

                let title_wide: Vec<u16> = title_owned.encode_utf16().chain(Some(0)).collect();
                let hwnd = unsafe {
                    CreateWindowExW(
                        Default::default(),
                        class_name,
                        PCWSTR(title_wide.as_ptr()),
                        WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                        x,
                        y,
                        w,
                        h,
                        None,
                        None,
                        hinstance,
                        None,
                    )
                    .expect("failed to create test target window")
                };

                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                }

                let _ = ready_tx.send(hwnd.0 as usize);

                let mut msg = MSG::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0).0 > 0 } {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }

                if !brush.is_invalid() {
                    unsafe {
                        let _ = DeleteObject(HGDIOBJ(brush.0));
                    }
                }
            })
            .expect("failed to spawn target window thread");

        let hwnd = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("timed out waiting for target window");
        Self {
            hwnd,
            join: Some(join),
        }
    }

    fn destroy(&mut self) {
        if self.hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(self.hwnd as *mut c_void),
                    WM_TEST_DESTROY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            self.hwnd = 0;
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for TargetWindowHandle {
    fn drop(&mut self) {
        self.destroy();
    }
}

unsafe extern "system" fn test_target_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TEST_DESTROY => {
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

#[derive(Default)]
struct MockDaemonState {
    registered: Mutex<Option<Value>>,
    unregistered: Mutex<Option<Value>>,
    events: Mutex<Vec<Value>>,
    notify: Notify,
}

impl MockDaemonState {
    async fn wait_for_registered(&self, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            if let Some(val) = self.registered.lock().unwrap().clone() {
                return val;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for register_runner_control"
            );
            tokio::time::timeout(remaining, notified)
                .await
                .expect("timed out waiting for register_runner_control");
        }
    }

    async fn wait_for_event<F>(&self, timeout: Duration, label: &str, pred: F) -> Value
    where
        F: Fn(&Value) -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            if let Some(found) = self
                .events
                .lock()
                .unwrap()
                .iter()
                .find(|v| pred(v))
                .cloned()
            {
                return found;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for event: {label}");
            tokio::time::timeout(remaining, notified)
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for event: {label}"));
        }
    }

    async fn wait_for_unregistered(&self, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            if let Some(val) = self.unregistered.lock().unwrap().clone() {
                return val;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for unregister_runner_control"
            );
            tokio::time::timeout(remaining, notified)
                .await
                .expect("timed out waiting for unregister_runner_control");
        }
    }
}

struct MockDaemonHandler {
    state: Arc<MockDaemonState>,
}

#[async_trait]
impl RpcHandler for MockDaemonHandler {
    async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "register_runner_control" => {
                *self.state.registered.lock().unwrap() = Some(params);
                self.state.notify.notify_waiters();
                Ok(json!({ "ok": true }))
            }
            "report_runner_event" => {
                self.state.events.lock().unwrap().push(params);
                self.state.notify.notify_waiters();
                Ok(json!({ "ok": true }))
            }
            "unregister_runner_control" => {
                *self.state.unregistered.lock().unwrap() = Some(params);
                self.state.notify.notify_waiters();
                Ok(json!({ "ok": true }))
            }
            other => Err(RpcError::method_not_found(other)),
        }
    }
}

struct EnumOverlayCtx {
    pid: u32,
    border: Option<usize>,
    ear_tab: Option<usize>,
}

unsafe extern "system" fn enum_overlay_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumOverlayCtx);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != ctx.pid {
        return TRUE;
    }

    let mut buf = [0u16; 128];
    let len = GetClassNameW(hwnd, &mut buf);
    if len > 0 {
        let class_name = String::from_utf16_lossy(&buf[..len as usize]);
        if class_name == BORDER_CLASS_NAME {
            ctx.border = Some(hwnd.0 as usize);
        } else if class_name == EAR_TAB_CLASS_NAME {
            ctx.ear_tab = Some(hwnd.0 as usize);
        }
    }
    TRUE
}

fn find_overlay_windows(pid: u32) -> (Option<usize>, Option<usize>) {
    let mut ctx = EnumOverlayCtx {
        pid,
        border: None,
        ear_tab: None,
    };
    let _ = unsafe { EnumWindows(Some(enum_overlay_proc), LPARAM((&mut ctx as *mut _) as isize)) };
    (ctx.border, ctx.ear_tab)
}

async fn wait_for_overlay_windows(pid: u32, timeout: Duration) -> (usize, usize) {
    let deadline = Instant::now() + timeout;
    loop {
        let (border, ear_tab) = find_overlay_windows(pid);
        if let (Some(b), Some(t)) = (border, ear_tab) {
            return (b, t);
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for overlay windows for pid {pid}: border={border:?}, ear_tab={ear_tab:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn window_ex_style(hwnd: usize) -> u32 {
    unsafe { GetWindowLongPtrW(HWND(hwnd as *mut c_void), GWL_EXSTYLE) as u32 }
}

fn is_window_visible(hwnd: usize) -> bool {
    unsafe { IsWindowVisible(HWND(hwnd as *mut c_void)).as_bool() }
}

fn z_index_from_top(target: usize, candidate_set: &[usize]) -> Vec<usize> {
    let mut above_order = Vec::new();
    let mut cur = unsafe { GetWindow(HWND(target as *mut c_void), GW_HWNDPREV) }.ok();
    let mut steps = 0;
    while let Some(w) = cur {
        if w.0.is_null() {
            break;
        }
        let val = w.0 as usize;
        if candidate_set.contains(&val) {
            above_order.push(val);
        }
        steps += 1;
        if steps > 512 {
            break;
        }
        cur = unsafe { GetWindow(w, GW_HWNDPREV) }.ok();
    }
    // Nearest to target first.
    above_order
}

#[tokio::test]
async fn overlay_attaches_without_stealing_focus_tracks_minimize_and_exits_on_target_destroy() {
    // 1. Create a real visible Win32 target window on a helper thread.
    let mut target = TargetWindowHandle::spawn("Overlay Target", 180, 140, 420, 320, 0x0040_6080);
    let target_hwnd = target.hwnd;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let initial_fg = unsafe { GetForegroundWindow().0 as usize };

    // 2. Start mock appkilnd IpcServer.
    let daemon_state = Arc::new(MockDaemonState::default());
    let mock_pipe = format!(r"\\.\pipe\appkilnd-overlay-test-{}", Uuid::new_v4());
    let ipc_server = IpcServer::bind(&mock_pipe).unwrap();
    let ipc_shutdown = CancellationToken::new();
    let ipc_task = tokio::spawn(ipc_server.serve(
        Arc::new(MockDaemonHandler {
            state: Arc::clone(&daemon_state),
        }),
        ipc_shutdown.clone(),
    ));

    // 3. Spawn appkiln-runner --mode overlay.
    let runner_bin = env!("CARGO_BIN_EXE_appkiln-runner");
    let child = Command::new(runner_bin)
        .args([
            "--mode",
            "overlay",
            "--app-id",
            "nativetest",
            "--target-hwnd",
            &target_hwnd.to_string(),
            "--pipe",
            &mock_pipe,
            "--border-width",
            "2",
            "--border-visible",
            "true",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn appkiln-runner --mode overlay");
    let runner_pid = child.id().expect("child pid missing");
    let mut guard = ChildKillGuard(Some(child));

    // 4. Verify register_runner_control arrives with mode == "overlay" and valid control_pipe.
    let reg = tokio::select! {
        val = daemon_state.wait_for_registered(Duration::from_secs(5)) => val,
        status = async { guard.0.as_mut().unwrap().wait().await } => {
            let mut child = guard.0.take().unwrap();
            let mut stdout_buf = String::new();
            let mut stderr_buf = String::new();
            if let Some(mut s) = child.stdout.take() {
                let _ = s.read_to_string(&mut stdout_buf).await;
            }
            if let Some(mut s) = child.stderr.take() {
                let _ = s.read_to_string(&mut stderr_buf).await;
            }
            panic!(
                "overlay runner exited before register_runner_control: status={status:?}\nstdout={stdout_buf}\nstderr={stderr_buf}"
            );
        }
    };
    assert_eq!(reg["app_id"], "nativetest");
    assert_eq!(reg["mode"], "overlay");
    assert_eq!(reg["hwnd"].as_u64(), Some(target_hwnd as u64));
    let control_pipe = reg["control_pipe"]
        .as_str()
        .expect("control_pipe must be string")
        .to_string();
    assert!(
        control_pipe.starts_with(r"\\.\pipe\appkiln-runner-nativetest-"),
        "unexpected control_pipe: {control_pipe}"
    );

    let mut ctrl = IpcClient::connect_with_retry(&control_pipe, Duration::from_secs(5))
        .await
        .expect("failed to connect to overlay control_pipe");

    // 5. Query get_window_bounds -> matches DWMWA_EXTENDED_FRAME_BOUNDS, visible, not minimized.
    let expected_rect = get_extended_frame_bounds(target_hwnd).expect("extended frame bounds");
    let bounds = ctrl
        .call("get_window_bounds", json!({}))
        .await
        .expect("get_window_bounds failed");
    assert_eq!(bounds["hwnd"].as_u64(), Some(target_hwnd as u64));
    assert_eq!(bounds["mode"], "overlay");
    assert_eq!(bounds["visible"], true);
    assert_eq!(bounds["minimized"], false);
    let reported_rect: RectPx =
        serde_json::from_value(bounds["rect"].clone()).expect("rect should deserialize");
    assert_eq!(reported_rect, expected_rect);
    assert!(bounds["dpi"].as_u64().unwrap_or(0) > 0);

    // 6. Verify window extended styles & non-activation (focus not stolen).
    let (border_hwnd, ear_tab_hwnd) = wait_for_overlay_windows(runner_pid, Duration::from_secs(3)).await;
    let border_ex = window_ex_style(border_hwnd);
    let required_common = WS_EX_LAYERED.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0;
    assert_eq!(
        border_ex & required_common,
        required_common,
        "border missing required ex styles: {border_ex:#x}"
    );
    assert_ne!(
        border_ex & WS_EX_TRANSPARENT.0,
        0,
        "border must carry WS_EX_TRANSPARENT: {border_ex:#x}"
    );
    assert!(is_window_visible(border_hwnd), "border should initially be visible");

    let ear_tab_ex = window_ex_style(ear_tab_hwnd);
    assert_eq!(
        ear_tab_ex & required_common,
        required_common,
        "ear-tab missing required ex styles: {ear_tab_ex:#x}"
    );
    assert_eq!(
        ear_tab_ex & WS_EX_TRANSPARENT.0,
        0,
        "ear-tab must NOT carry WS_EX_TRANSPARENT: {ear_tab_ex:#x}"
    );
    assert!(is_window_visible(ear_tab_hwnd), "ear-tab should initially be visible");

    let after_attach_fg = unsafe { GetForegroundWindow().0 as usize };
    assert_ne!(after_attach_fg, border_hwnd, "border stole foreground focus");
    assert_ne!(after_attach_fg, ear_tab_hwnd, "ear-tab stole foreground focus");
    if initial_fg != 0 {
        assert_eq!(
            after_attach_fg, initial_fg,
            "overlay stole foreground focus from initial window"
        );
    }

    // Verify clicking the ear-tab emits EarTabClicked without stealing focus.
    unsafe {
        let _ = PostMessageW(
            HWND(ear_tab_hwnd as *mut c_void),
            WM_LBUTTONUP,
            WPARAM(0),
            LPARAM(0),
        );
    }
    let ear_evt = daemon_state
        .wait_for_event(Duration::from_secs(3), "ear_tab_clicked", |v| {
            v["event"]["event"] == "ear_tab_clicked"
        })
        .await;
    assert_eq!(ear_evt["app_id"], "nativetest");
    let after_click_fg = unsafe { GetForegroundWindow().0 as usize };
    assert_ne!(after_click_fg, ear_tab_hwnd, "ear-tab click stole focus");

    // Verify unsupported web-only commands return explicit errors.
    let pick_err = ctrl
        .call("set_pick_mode", json!({ "enabled": true }))
        .await
        .expect_err("set_pick_mode must fail in overlay mode");
    assert!(
        pick_err.to_string().contains("unsupported in overlay mode"),
        "unexpected set_pick_mode error: {pick_err}"
    );
    let reload_err = ctrl
        .call("reload_page", json!({}))
        .await
        .expect_err("reload_page must fail in overlay mode");
    assert!(
        reload_err.to_string().contains("unsupported in overlay mode"),
        "unexpected reload_page error: {reload_err}"
    );

    // Verify Z-order keeps overlay strictly below an unrelated covering window above target.
    let cover = TargetWindowHandle::spawn("Cover Window", 160, 120, 500, 380, 0x0020_3040);
    unsafe {
        let _ = SetWindowPos(
            HWND(cover.hwnd as *mut c_void),
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        );
    }
    tokio::time::sleep(Duration::from_millis(350)).await;
    let order = z_index_from_top(target_hwnd, &[border_hwnd, ear_tab_hwnd, cover.hwnd]);
    assert!(
        order.contains(&border_hwnd) && order.contains(&ear_tab_hwnd) && order.contains(&cover.hwnd),
        "expected border, ear_tab, and cover above target, got {order:?}"
    );
    let pos_border = order.iter().position(|&h| h == border_hwnd).unwrap();
    let pos_tab = order.iter().position(|&h| h == ear_tab_hwnd).unwrap();
    let pos_cover = order.iter().position(|&h| h == cover.hwnd).unwrap();
    assert!(
        pos_border < pos_cover && pos_tab < pos_cover,
        "overlay rose above unrelated covering window: order={order:?}"
    );
    drop(cover);

    // 7. set_border_style({ visible: false, width_px: 1 }) and capture_preview -> PNG magic bytes.
    let border_res = ctrl
        .call("set_border_style", json!({ "visible": false, "width_px": 1 }))
        .await
        .expect("set_border_style failed");
    assert_eq!(border_res["ok"], true);
    assert!(
        !is_window_visible(border_hwnd),
        "border window should hide when border_style.visible == false"
    );

    let cap = ctrl
        .call("capture_preview", json!({}))
        .await
        .expect("capture_preview failed");
    let png_b64 = cap["png_base64"].as_str().expect("png_base64 string");
    let png_bytes = BASE64_STANDARD.decode(png_b64).expect("valid base64 PNG");
    assert!(png_bytes.starts_with(PNG_MAGIC), "decoded bytes are not a PNG");
    assert!(cap["width"].as_u64().unwrap_or(0) > 0, "width must be > 0");
    assert!(cap["height"].as_u64().unwrap_or(0) > 0, "height must be > 0");

    // 8. Minimize target window -> get_window_bounds reports minimized == true and overlay hides.
    unsafe {
        let _ = ShowWindowAsync(HWND(target_hwnd as *mut c_void), SW_MINIMIZE);
    }
    let min_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let min_bounds = ctrl
            .call("get_window_bounds", json!({}))
            .await
            .expect("get_window_bounds while minimized");
        if min_bounds["minimized"] == true
            && !is_window_visible(border_hwnd)
            && !is_window_visible(ear_tab_hwnd)
        {
            break;
        }
        assert!(
            Instant::now() < min_deadline,
            "overlay did not hide on minimize: bounds={min_bounds}, border_vis={}, tab_vis={}",
            is_window_visible(border_hwnd),
            is_window_visible(ear_tab_hwnd)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 9. Destroy target window -> runner exits cleanly within 3s, sends WindowClosed & unregister.
    let destroy_start = Instant::now();
    target.destroy();

    let status = tokio::time::timeout(Duration::from_secs(3), guard.0.as_mut().unwrap().wait())
        .await
        .expect("overlay runner did not exit within 3s after target window destroy")
        .expect("failed waiting for overlay runner");
    guard.0 = None;
    assert!(
        status.success(),
        "expected clean exit code 0 after target destroy, got {status:?} in {:?}",
        destroy_start.elapsed()
    );

    let closed_evt = daemon_state
        .wait_for_event(Duration::from_secs(2), "window_closed", |v| {
            v["event"]["event"] == "window_closed"
        })
        .await;
    assert_eq!(closed_evt["app_id"], "nativetest");

    let unreg = daemon_state
        .wait_for_unregistered(Duration::from_secs(2))
        .await;
    assert_eq!(unreg["app_id"], "nativetest");

    ipc_shutdown.cancel();
    let _ = ipc_task.await;
}

#[tokio::test]
async fn overlay_exits_cleanly_when_target_hwnd_already_closed() {
    let mut target = TargetWindowHandle::spawn("Ephemeral Target", 100, 100, 200, 150, 0x0010_2030);
    let dead_hwnd = target.hwnd;
    target.destroy();

    let runner_bin = env!("CARGO_BIN_EXE_appkiln-runner");
    let output = Command::new(runner_bin)
        .args([
            "--mode",
            "overlay",
            "--app-id",
            "deadtarget",
            "--target-hwnd",
            &dead_hwnd.to_string(),
        ])
        .output()
        .await
        .expect("failed to execute appkiln-runner");

    assert!(
        output.status.success(),
        "expected clean exit 0 for closed target HWND, got {:?}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}
