use crate::control_ipc::{event_channel, CapturePreviewReply, ControlHandle, RunnerCommand};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use fictil_window::{
    capture_window_png, enable_per_monitor_v2_dpi, get_extended_frame_bounds,
    get_monitor_work_area, get_window_dpi, set_process_aumid, BorderStyle, NativeWindowTracker,
    OverlayRunnerConfig, RectPx, RunnerEventPayload, WindowBoundsSnapshot, WindowMode,
    WindowTrackerEvent,
};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use tokio::sync::oneshot;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, GetWindow,
    GetWindowLongPtrW, IsIconic, IsWindow, IsWindowVisible, KillTimer, LoadCursorW, PostMessageW,
    PostQuitMessage, RegisterClassExW, SetCursor, SetForegroundWindow, SetTimer, SetWindowPos,
    ShowWindow, ShowWindowAsync, TranslateMessage, UpdateLayeredWindow, GWL_EXSTYLE, GW_HWNDPREV,
    HTTRANSPARENT, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, IDC_HAND, MA_NOACTIVATE, MSG,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_RESTORE, ULW_ALPHA, WM_APP,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCHITTEST,
    WM_SETCURSOR, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const BORDER_CLASS_NAME: PCWSTR = w!("FictilOverlayBorder");
const EAR_TAB_CLASS_NAME: PCWSTR = w!("FictilOverlayEarTab");

const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_APP_TRACKER_EVENT: u32 = WM_APP + 0x101;
const WM_APP_CONTROL_CMD: u32 = WM_APP + 0x102;
const TIMER_SAFETY_POLL_ID: usize = 1;
const SAFETY_POLL_INTERVAL_MS: u32 = 200;
const MAX_Z_WALK_STEPS: usize = 32;

const TERRACOTTA_R: u8 = 0xB8;
const TERRACOTTA_G: u8 = 0x4A;
const TERRACOTTA_B: u8 = 0x27;
const TERRACOTTA_ALPHA: u8 = 230;

const TERRACOTTA_HOVER_R: u8 = 0xC8;
const TERRACOTTA_HOVER_G: u8 = 0x56;
const TERRACOTTA_HOVER_B: u8 = 0x30;
const TERRACOTTA_HOVER_ALPHA: u8 = 242;

const GRIP_DOT_R: u8 = 0xFA;
const GRIP_DOT_G: u8 = 0xF5;
const GRIP_DOT_B: u8 = 0xF0;
const GRIP_DOT_ALPHA: u8 = 225;

const EAR_TAB_LOGICAL_WIDTH: f32 = 20.0;
const EAR_TAB_LOGICAL_HEIGHT: f32 = 60.0;
const EAR_TAB_CORNER_RADIUS: f32 = 6.0;

struct ScreenDcGuard(HDC);

impl Drop for ScreenDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = ReleaseDC(None, self.0);
            }
        }
    }
}

struct MemDcGuard(HDC);

impl Drop for MemDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct SelectedDibGuard {
    mem_dc: HDC,
    old_obj: HGDIOBJ,
    bitmap: HBITMAP,
}

impl Drop for SelectedDibGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_dc.is_invalid() && !self.old_obj.is_invalid() {
                let _ = SelectObject(self.mem_dc, self.old_obj);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            }
        }
    }
}

struct WindowGuard(HWND);

impl WindowGuard {
    fn hwnd(&self) -> HWND {
        self.0
    }
}

impl Drop for WindowGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() && unsafe { IsWindow(self.0).as_bool() } {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
}

struct TimerGuard {
    hwnd: HWND,
    id: usize,
    active: bool,
}

impl TimerGuard {
    fn stop(&mut self) {
        if self.active && !self.hwnd.0.is_null() && unsafe { IsWindow(self.hwnd).as_bool() } {
            unsafe {
                let _ = KillTimer(self.hwnd, self.id);
            }
        }
        self.active = false;
    }
}

impl Drop for TimerGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Default)]
struct TrackerSignals {
    sync_pending: AtomicBool,
    closed: AtomicBool,
}

struct OverlayState {
    target_hwnd: usize,
    border_hwnd: HWND,
    ear_tab_hwnd: HWND,
    border_style: BorderStyle,
    control: ControlHandle,
    tracker_signals: Arc<TrackerSignals>,
    cmd_queue: Arc<Mutex<VecDeque<RunnerCommand>>>,
    last_bounds: Option<WindowBoundsSnapshot>,
    last_border_rect: Option<RectPx>,
    last_border_style: Option<BorderStyle>,
    last_tab_rect: Option<RectPx>,
    last_tab_docked_right: Option<bool>,
    last_tab_dpi: Option<u32>,
    last_tab_hovered: Option<bool>,
    tab_hovered: bool,
    tracking_mouse_leave: bool,
    exiting: bool,
    window_closed_emitted: bool,
}

impl OverlayState {
    fn sync_overlay(&mut self, timer: &mut TimerGuard, emit_bounds_event: bool) {
        if self.exiting {
            return;
        }
        if self.tracker_signals.closed.load(Ordering::SeqCst) || !is_window_alive(self.target_hwnd) {
            self.begin_exit(timer, true);
            return;
        }

        let bounds = match query_target_bounds(self.target_hwnd) {
            Ok(snapshot) => snapshot,
            Err(_) => {
                self.begin_exit(timer, true);
                return;
            }
        };

        if self.last_bounds != Some(bounds) {
            self.last_bounds = Some(bounds);
            if emit_bounds_event {
                self.control
                    .emit_event(RunnerEventPayload::BoundsChanged { bounds });
            }
        }

        let target_shown = bounds.visible && !bounds.minimized && bounds.rect.is_valid();
        if !target_shown {
            hide_if_visible(self.border_hwnd);
            hide_if_visible(self.ear_tab_hwnd);
            return;
        }

        let border_shown = self.border_style.visible;
        if border_shown {
            match plan_border_update(
                self.last_border_rect,
                self.last_border_style,
                bounds.rect,
                self.border_style,
            ) {
                LayeredUpdateAction::Noop => {}
                LayeredUpdateAction::MoveOnly => {
                    if move_layered_window(self.border_hwnd, bounds.rect).is_ok() {
                        self.last_border_rect = Some(bounds.rect);
                    }
                }
                LayeredUpdateAction::Repaint => {
                    let width = bounds.rect.width() as u32;
                    let height = bounds.rect.height() as u32;
                    let thickness = self.border_style.width_px;
                    if update_layered_window(self.border_hwnd, bounds.rect, |buf| {
                        paint_border_bgra(buf, width, height, thickness);
                    })
                    .is_ok()
                    {
                        self.last_border_rect = Some(bounds.rect);
                        self.last_border_style = Some(self.border_style);
                    }
                }
            }
        } else {
            hide_if_visible(self.border_hwnd);
        }

        let (tab_rect, docked_right) =
            compute_ear_tab_rect(bounds.rect, bounds.work_area, bounds.dpi);
        match plan_ear_tab_update(
            self.last_tab_rect,
            self.last_tab_docked_right,
            self.last_tab_dpi,
            self.last_tab_hovered,
            tab_rect,
            docked_right,
            bounds.dpi,
            self.tab_hovered,
        ) {
            LayeredUpdateAction::Noop => {}
            LayeredUpdateAction::MoveOnly => {
                if move_layered_window(self.ear_tab_hwnd, tab_rect).is_ok() {
                    self.last_tab_rect = Some(tab_rect);
                }
            }
            LayeredUpdateAction::Repaint => {
                let width = tab_rect.width() as u32;
                let height = tab_rect.height() as u32;
                let dpi = bounds.dpi;
                let hovered = self.tab_hovered;
                if update_layered_window(self.ear_tab_hwnd, tab_rect, |buf| {
                    paint_ear_tab_bgra(buf, width, height, dpi, docked_right, hovered);
                })
                .is_ok()
                {
                    self.last_tab_rect = Some(tab_rect);
                    self.last_tab_docked_right = Some(docked_right);
                    self.last_tab_dpi = Some(bounds.dpi);
                    self.last_tab_hovered = Some(hovered);
                }
            }
        }

        ensure_z_order(
            self.border_hwnd,
            self.ear_tab_hwnd,
            HWND(self.target_hwnd as *mut c_void),
            border_shown,
        );
    }

    fn drain_commands(&mut self, timer: &mut TimerGuard) {
        loop {
            let cmd = {
                let mut queue = self.cmd_queue.lock().unwrap_or_else(|e| e.into_inner());
                queue.pop_front()
            };
            let Some(cmd) = cmd else { break };
            self.handle_command(cmd, timer);
            if self.exiting {
                break;
            }
        }
    }

    fn handle_command(&mut self, cmd: RunnerCommand, timer: &mut TimerGuard) {
        match cmd {
            RunnerCommand::CapturePreview { reply } => {
                if !is_window_alive(self.target_hwnd) {
                    let _ = reply.send(Err("target window is no longer valid".into()));
                    return;
                }
                spawn_overlay_capture(self.target_hwnd, reply);
            }
            RunnerCommand::SetPickMode { reply, .. } => {
                let _ = reply.send(Err("unsupported in overlay mode".into()));
            }
            RunnerCommand::ReloadPage { reply } => {
                let _ = reply.send(Err("unsupported in overlay mode".into()));
            }
            RunnerCommand::SetBorderStyle { style, reply } => {
                self.border_style = style.clamped();
                self.last_border_style = None;
                self.sync_overlay(timer, false);
                let _ = reply.send(Ok(()));
            }
            RunnerCommand::SetDownloadDir { reply, .. } => {
                let _ = reply.send(Ok(()));
            }
            RunnerCommand::UpdateNetworkPolicy { reply, .. } => {
                let _ = reply.send(Ok(()));
            }
            RunnerCommand::GetWindowBounds { reply } => {
                let res = query_target_bounds(self.target_hwnd);
                let _ = reply.send(res);
            }
            RunnerCommand::FocusWindow { reply } => {
                if !is_window_alive(self.target_hwnd) {
                    let _ = reply.send(Err("target window is no longer valid".into()));
                    return;
                }
                let handle = HWND(self.target_hwnd as *mut c_void);
                unsafe {
                    if IsIconic(handle).as_bool() {
                        let _ = ShowWindowAsync(handle, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(handle);
                }
                let _ = reply.send(Ok(()));
            }
            RunnerCommand::Shutdown { reply } => {
                let _ = reply.send(Ok(()));
                self.begin_exit(timer, true);
            }
        }
    }

    fn begin_exit(&mut self, timer: &mut TimerGuard, emit_closed: bool) {
        if self.exiting {
            return;
        }
        self.exiting = true;
        if emit_closed && !self.window_closed_emitted {
            self.window_closed_emitted = true;
            self.control.emit_event(RunnerEventPayload::WindowClosed);
        }
        timer.stop();
        hide_if_visible(self.border_hwnd);
        hide_if_visible(self.ear_tab_hwnd);
        unsafe {
            PostQuitMessage(0);
        }
    }
}

unsafe extern "system" fn border_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn ear_tab_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => LRESULT(0),
        WM_SETCURSOR => {
            if let Ok(cursor) = LoadCursorW(None, IDC_HAND) {
                let _ = SetCursor(cursor);
            }
            LRESULT(1)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn register_window_class(
    class_name: PCWSTR,
    wnd_proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> Result<(), String> {
    let hinstance = unsafe { GetModuleHandleW(None) }
        .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 {
        let err = windows::core::Error::from_win32();
        if err.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
            return Err(format!("RegisterClassExW failed: {err}"));
        }
    }
    Ok(())
}

fn create_overlay_window(
    class_name: PCWSTR,
    ex_style: windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE,
) -> Result<WindowGuard, String> {
    let hinstance = unsafe { GetModuleHandleW(None) }
        .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class_name,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            hinstance,
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW failed: {e}"))?;
    if hwnd.0.is_null() {
        return Err("CreateWindowExW returned null HWND".into());
    }
    Ok(WindowGuard(hwnd))
}

fn is_window_alive(hwnd: usize) -> bool {
    hwnd != 0 && unsafe { IsWindow(HWND(hwnd as *mut c_void)).as_bool() }
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    let res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    };
    res.is_ok() && cloaked != 0
}

fn is_window_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

fn is_topmost(hwnd: HWND) -> bool {
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
    (ex_style & WS_EX_TOPMOST.0) != 0
}

fn prev_window(hwnd: HWND) -> Option<HWND> {
    unsafe { GetWindow(hwnd, GW_HWNDPREV) }
        .ok()
        .filter(|h| !h.0.is_null())
}

fn hide_if_visible(hwnd: HWND) {
    if is_window_visible(hwnd) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

fn query_target_bounds(hwnd: usize) -> Result<WindowBoundsSnapshot, String> {
    if !is_window_alive(hwnd) {
        return Err("target window is no longer valid".into());
    }
    let handle = HWND(hwnd as *mut c_void);
    let rect = get_extended_frame_bounds(hwnd).map_err(|e| e.to_string())?;
    let work_area = get_monitor_work_area(hwnd).map_err(|e| e.to_string())?;
    let dpi = get_window_dpi(hwnd);
    let minimized = unsafe { IsIconic(handle).as_bool() };
    let visible = is_window_visible(handle) && !is_window_cloaked(handle);
    Ok(WindowBoundsSnapshot {
        hwnd,
        rect,
        work_area,
        dpi,
        visible,
        minimized,
        mode: WindowMode::Overlay,
    })
}

fn find_foreign_window_above(target_hwnd: HWND, border_hwnd: HWND, ear_tab_hwnd: HWND) -> Option<HWND> {
    let mut cur = prev_window(target_hwnd);
    let mut steps = 0usize;
    while let Some(w) = cur {
        if w != border_hwnd && w != ear_tab_hwnd {
            return Some(w);
        }
        steps += 1;
        if steps >= MAX_Z_WALK_STEPS {
            break;
        }
        cur = prev_window(w);
    }
    None
}

fn ensure_z_order(
    border_hwnd: HWND,
    ear_tab_hwnd: HWND,
    target_hwnd: HWND,
    border_shown: bool,
) {
    let target_topmost = is_topmost(target_hwnd);
    let border_vis = is_window_visible(border_hwnd);
    let tab_vis = is_window_visible(ear_tab_hwnd);

    let already_ordered = if border_shown {
        border_vis
            && tab_vis
            && is_topmost(border_hwnd) == target_topmost
            && is_topmost(ear_tab_hwnd) == target_topmost
            && prev_window(target_hwnd) == Some(border_hwnd)
            && prev_window(border_hwnd) == Some(ear_tab_hwnd)
    } else {
        !border_vis
            && tab_vis
            && is_topmost(ear_tab_hwnd) == target_topmost
            && prev_window(target_hwnd) == Some(ear_tab_hwnd)
    };
    if already_ordered {
        return;
    }

    let base_flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
    let tab_flags = if tab_vis {
        base_flags
    } else {
        base_flags | SWP_SHOWWINDOW
    };
    let border_flags = if border_vis {
        base_flags
    } else {
        base_flags | SWP_SHOWWINDOW
    };

    let foreign_above = find_foreign_window_above(target_hwnd, border_hwnd, ear_tab_hwnd);

    unsafe {
        if target_topmost {
            if !is_topmost(ear_tab_hwnd) {
                let _ = SetWindowPos(ear_tab_hwnd, HWND_TOPMOST, 0, 0, 0, 0, base_flags);
            }
            if border_shown && !is_topmost(border_hwnd) {
                let _ = SetWindowPos(border_hwnd, HWND_TOPMOST, 0, 0, 0, 0, base_flags);
            }
            let anchor = match foreign_above {
                Some(w) if is_topmost(w) => w,
                _ => HWND_TOPMOST,
            };
            let _ = SetWindowPos(ear_tab_hwnd, anchor, 0, 0, 0, 0, tab_flags);
            if border_shown {
                let _ = SetWindowPos(border_hwnd, ear_tab_hwnd, 0, 0, 0, 0, border_flags);
            }
        } else {
            if is_topmost(ear_tab_hwnd) {
                let _ = SetWindowPos(ear_tab_hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, base_flags);
            }
            if border_shown && is_topmost(border_hwnd) {
                let _ = SetWindowPos(border_hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, base_flags);
            }
            let anchor = match foreign_above {
                Some(w) if !is_topmost(w) => w,
                _ => HWND_TOP,
            };
            let _ = SetWindowPos(ear_tab_hwnd, anchor, 0, 0, 0, 0, tab_flags);
            if border_shown {
                let _ = SetWindowPos(border_hwnd, ear_tab_hwnd, 0, 0, 0, 0, border_flags);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayeredUpdateAction {
    Noop,
    MoveOnly,
    Repaint,
}

fn plan_border_update(
    last_rect: Option<RectPx>,
    last_style: Option<BorderStyle>,
    next_rect: RectPx,
    next_style: BorderStyle,
) -> LayeredUpdateAction {
    match (last_rect, last_style) {
        (Some(prev_rect), Some(prev_style)) if prev_style == next_style => {
            if prev_rect == next_rect {
                LayeredUpdateAction::Noop
            } else if prev_rect.width() == next_rect.width()
                && prev_rect.height() == next_rect.height()
            {
                LayeredUpdateAction::MoveOnly
            } else {
                LayeredUpdateAction::Repaint
            }
        }
        _ => LayeredUpdateAction::Repaint,
    }
}

#[allow(clippy::too_many_arguments)]
fn plan_ear_tab_update(
    last_rect: Option<RectPx>,
    last_docked_right: Option<bool>,
    last_dpi: Option<u32>,
    last_hovered: Option<bool>,
    next_rect: RectPx,
    next_docked_right: bool,
    next_dpi: u32,
    next_hovered: bool,
) -> LayeredUpdateAction {
    match (last_rect, last_docked_right, last_dpi, last_hovered) {
        (Some(prev_rect), Some(prev_side), Some(prev_dpi), Some(prev_hover))
            if prev_side == next_docked_right
                && prev_dpi == next_dpi
                && prev_hover == next_hovered =>
        {
            if prev_rect == next_rect {
                LayeredUpdateAction::Noop
            } else if prev_rect.width() == next_rect.width()
                && prev_rect.height() == next_rect.height()
            {
                LayeredUpdateAction::MoveOnly
            } else {
                LayeredUpdateAction::Repaint
            }
        }
        _ => LayeredUpdateAction::Repaint,
    }
}

fn move_layered_window(hwnd: HWND, rect: RectPx) -> Result<(), String> {
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            rect.left,
            rect.top,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    }
    .map_err(|e| format!("SetWindowPos move-only failed: {e}"))
}

fn update_layered_window(
    hwnd: HWND,
    rect: RectPx,
    paint: impl FnOnce(&mut [u8]),
) -> Result<(), String> {
    let width = rect.width();
    let height = rect.height();
    if width <= 0 || height <= 0 {
        return Err(format!("invalid layered window size: {width}x{height}"));
    }
    let total_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "layered window pixel buffer overflow".to_string())?;

    let screen_dc = unsafe { GetDC(None) };
    if screen_dc.is_invalid() {
        return Err("GetDC(None) returned null".into());
    }
    let _screen_guard = ScreenDcGuard(screen_dc);

    let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
    if mem_dc.is_invalid() {
        return Err("CreateCompatibleDC returned null".into());
    }
    let _mem_guard = MemDcGuard(mem_dc);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down BGRA DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = ptr::null_mut();
    let bitmap = unsafe { CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) }
        .map_err(|e| format!("CreateDIBSection failed: {e}"))?;
    if bitmap.is_invalid() || bits_ptr.is_null() {
        if !bitmap.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
            }
        }
        return Err("CreateDIBSection returned null buffer".into());
    }

    let old_obj = unsafe { SelectObject(mem_dc, HGDIOBJ(bitmap.0)) };
    if old_obj.is_invalid() || old_obj.0 == (-1isize as *mut c_void) {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
        }
        return Err("SelectObject failed for layered DIB".into());
    }
    let _dib_guard = SelectedDibGuard {
        mem_dc,
        old_obj,
        bitmap,
    };

    let pixels = unsafe { std::slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), total_bytes) };
    // CreateDIBSection(hSection = NULL) returns zero-initialized pages, so avoid a redundant memset.
    paint(pixels);

    let pt_dst = POINT {
        x: rect.left,
        y: rect.top,
    };
    let size = SIZE {
        cx: width,
        cy: height,
    };
    let pt_src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };

    unsafe {
        UpdateLayeredWindow(
            hwnd,
            screen_dc,
            Some(&pt_dst),
            Some(&size),
            mem_dc,
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
    }
    .map_err(|e| format!("UpdateLayeredWindow failed: {e}"))
}

fn premultiply_rgba(r: u8, g: u8, b: u8, a: u8) -> [u8; 4] {
    let alpha = u32::from(a);
    let pr = ((u32::from(r) * alpha + 127) / 255) as u8;
    let pg = ((u32::from(g) * alpha + 127) / 255) as u8;
    let pb = ((u32::from(b) * alpha + 127) / 255) as u8;
    [pb, pg, pr, a]
}

fn paint_border_bgra(buf: &mut [u8], width: u32, height: u32, border_width_px: u32) {
    let w = width as usize;
    let h = height as usize;
    let bw = (border_width_px as usize).min(w).min(h);
    if bw == 0 {
        return;
    }
    let pixel = premultiply_rgba(TERRACOTTA_R, TERRACOTTA_G, TERRACOTTA_B, TERRACOTTA_ALPHA);
    for y in 0..h {
        let on_horizontal = y < bw || y >= h - bw;
        let row_offset = y * w * 4;
        if on_horizontal {
            for x in 0..w {
                let idx = row_offset + x * 4;
                buf[idx..idx + 4].copy_from_slice(&pixel);
            }
        } else {
            for x in 0..bw {
                let left_idx = row_offset + x * 4;
                let right_idx = row_offset + (w - 1 - x) * 4;
                buf[left_idx..left_idx + 4].copy_from_slice(&pixel);
                buf[right_idx..right_idx + 4].copy_from_slice(&pixel);
            }
        }
    }
}

fn compute_ear_tab_rect(target: RectPx, work_area: RectPx, dpi: u32) -> (RectPx, bool) {
    let scale = (dpi as f32 / 96.0).max(1.0);
    let raw_w = (EAR_TAB_LOGICAL_WIDTH * scale).round() as i32;
    let raw_h = (EAR_TAB_LOGICAL_HEIGHT * scale).round() as i32;

    let work_w = work_area.width().max(1);
    let work_h = work_area.height().max(1);
    let tab_w = raw_w.clamp(16, 48).min(work_w);
    let max_h = target.height().max(16).min(work_h);
    let tab_h = raw_h.clamp(40, 140).min(max_h).max(1);

    let fits_right = target
        .right
        .checked_add(tab_w)
        .map_or(false, |r| r <= work_area.right);
    let (mut tab_x, docked_right) = if fits_right {
        (target.right, true)
    } else {
        (target.left.saturating_sub(tab_w), false)
    };
    let max_x = work_area.right.saturating_sub(tab_w).max(work_area.left);
    tab_x = tab_x.clamp(work_area.left, max_x);

    let desired_y = target
        .top
        .saturating_add(target.height().saturating_sub(tab_h) / 2);
    let max_y = work_area.bottom.saturating_sub(tab_h).max(work_area.top);
    let tab_y = desired_y.clamp(work_area.top, max_y);

    (
        RectPx {
            left: tab_x,
            top: tab_y,
            right: tab_x.saturating_add(tab_w),
            bottom: tab_y.saturating_add(tab_h),
        },
        docked_right,
    )
}

fn paint_ear_tab_bgra(
    buf: &mut [u8],
    width: u32,
    height: u32,
    dpi: u32,
    docked_right: bool,
    hovered: bool,
) {
    let w = width as f32;
    let h = height as f32;
    let scale = (dpi as f32 / 96.0).max(1.0);
    let radius = (EAR_TAB_CORNER_RADIUS * scale)
        .min(w * 0.5)
        .min(h * 0.5);

    let (bg_r, bg_g, bg_b, bg_a) = if hovered {
        (
            TERRACOTTA_HOVER_R,
            TERRACOTTA_HOVER_G,
            TERRACOTTA_HOVER_B,
            TERRACOTTA_HOVER_ALPHA,
        )
    } else {
        (TERRACOTTA_R, TERRACOTTA_G, TERRACOTTA_B, TERRACOTTA_ALPHA)
    };

    let dot_radius = (1.6 * scale).max(1.2);
    let dot_spacing = (7.5 * scale).min(h * 0.28);
    let cx = w * 0.5;
    let cy = h * 0.5;
    let dot_centers_y = [cy - dot_spacing, cy, cy + dot_spacing];

    for py in 0..height {
        for px in 0..width {
            let x = px as f32 + 0.5;
            let y = py as f32 + 0.5;

            // Round only the outer corners so the inner edge sits flush against target_hwnd.
            let outer_corner_dist = if docked_right {
                if x > w - radius && y < radius {
                    ((x - (w - radius)).powi(2) + (y - radius).powi(2)).sqrt() - radius
                } else if x > w - radius && y > h - radius {
                    ((x - (w - radius)).powi(2) + (y - (h - radius)).powi(2)).sqrt() - radius
                } else {
                    -1.0
                }
            } else if x < radius && y < radius {
                ((x - radius).powi(2) + (y - radius).powi(2)).sqrt() - radius
            } else if x < radius && y > h - radius {
                ((x - radius).powi(2) + (y - (h - radius)).powi(2)).sqrt() - radius
            } else {
                -1.0
            };

            let bg_cov = (0.5 - outer_corner_dist).clamp(0.0, 1.0);
            if bg_cov <= 0.0 {
                continue;
            }

            let mut dot_cov = 0.0f32;
            for &dy in &dot_centers_y {
                let d = ((x - cx).powi(2) + (y - dy).powi(2)).sqrt() - dot_radius;
                dot_cov = dot_cov.max((0.5 - d).clamp(0.0, 1.0));
            }

            let out_a = (bg_a as f32 * bg_cov) / 255.0;
            let dot_blend = (dot_cov * GRIP_DOT_ALPHA as f32 / 255.0).clamp(0.0, 1.0);

            let r = bg_r as f32 * (1.0 - dot_blend) + GRIP_DOT_R as f32 * dot_blend;
            let g = bg_g as f32 * (1.0 - dot_blend) + GRIP_DOT_G as f32 * dot_blend;
            let b = bg_b as f32 * (1.0 - dot_blend) + GRIP_DOT_B as f32 * dot_blend;

            let idx = (py as usize * width as usize + px as usize) * 4;
            let pixel = premultiply_rgba(
                r.round().clamp(0.0, 255.0) as u8,
                g.round().clamp(0.0, 255.0) as u8,
                b.round().clamp(0.0, 255.0) as u8,
                (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
            );
            buf[idx..idx + 4].copy_from_slice(&pixel);
        }
    }
}

fn spawn_overlay_capture(
    target_hwnd: usize,
    reply: oneshot::Sender<Result<CapturePreviewReply, String>>,
) {
    let reply_slot = Arc::new(Mutex::new(Some(reply)));
    let slot_for_thread = Arc::clone(&reply_slot);
    let spawn_res = thread::Builder::new()
        .name("fictil-overlay-capture".into())
        .spawn(move || {
            let res = capture_window_png(target_hwnd)
                .map(|shot| CapturePreviewReply {
                    png_base64: BASE64_STANDARD.encode(&shot.png_bytes),
                    width: shot.width,
                    height: shot.height,
                    source: shot.source,
                })
                .map_err(|e| e.to_string());
            if let Some(tx) = slot_for_thread.lock().ok().and_then(|mut g| g.take()) {
                let _ = tx.send(res);
            }
        });
    if let Err(err) = spawn_res {
        if let Some(tx) = reply_slot.lock().ok().and_then(|mut g| g.take()) {
            let _ = tx.send(Err(format!("failed to spawn overlay capture thread: {err}")));
        }
    }
}

fn arm_mouse_leave(hwnd: HWND) {
    let mut tme = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

pub fn run(config: OverlayRunnerConfig) -> Result<(), String> {
    enable_per_monitor_v2_dpi();
    set_process_aumid(&config.app_id).map_err(|e| e.to_string())?;

    if !is_window_alive(config.target_hwnd) {
        return Ok(());
    }

    register_window_class(BORDER_CLASS_NAME, border_wnd_proc)?;
    register_window_class(EAR_TAB_CLASS_NAME, ear_tab_wnd_proc)?;

    let border_guard = create_overlay_window(
        BORDER_CLASS_NAME,
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
    )?;
    let ear_tab_guard = create_overlay_window(
        EAR_TAB_CLASS_NAME,
        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
    )?;

    let border_hwnd = border_guard.hwnd();
    let ear_tab_hwnd = ear_tab_guard.hwnd();
    let ear_tab_hwnd_usize = ear_tab_hwnd.0 as usize;

    let cmd_queue: Arc<Mutex<VecDeque<RunnerCommand>>> = Arc::new(Mutex::new(VecDeque::new()));
    let cmd_queue_for_dispatch = Arc::clone(&cmd_queue);
    let dispatcher = Arc::new(move |cmd: RunnerCommand| {
        {
            let mut q = cmd_queue_for_dispatch
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            q.push_back(cmd);
        }
        unsafe {
            let _ = PostMessageW(
                HWND(ear_tab_hwnd_usize as *mut c_void),
                WM_APP_CONTROL_CMD,
                WPARAM(0),
                LPARAM(0),
            );
        }
    });

    let (event_tx, event_rx) = event_channel();
    let control = ControlHandle::start(
        config.app_id.clone(),
        std::process::id(),
        config.target_hwnd,
        WindowMode::Overlay,
        config.daemon_pipe.clone(),
        dispatcher,
        event_tx,
        event_rx,
    )?;

    let tracker_signals = Arc::new(TrackerSignals::default());
    let signals_for_tracker = Arc::clone(&tracker_signals);
    let tracker = NativeWindowTracker::start_for_hwnd(
        config.target_hwnd,
        Arc::new(move |evt| {
            let should_post = match evt {
                WindowTrackerEvent::Closed(_) => {
                    let prev = signals_for_tracker.closed.swap(true, Ordering::SeqCst);
                    !prev
                }
                WindowTrackerEvent::Attached(_)
                | WindowTrackerEvent::BoundsChanged { .. }
                | WindowTrackerEvent::Minimized(_)
                | WindowTrackerEvent::Restored(_)
                | WindowTrackerEvent::Hidden(_) => {
                    let prev = signals_for_tracker
                        .sync_pending
                        .swap(true, Ordering::SeqCst);
                    !prev
                }
            };
            if should_post {
                unsafe {
                    let _ = PostMessageW(
                        HWND(ear_tab_hwnd_usize as *mut c_void),
                        WM_APP_TRACKER_EVENT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }),
    )
    .map_err(|e| format!("failed to start native window tracker: {e}"))?;

    let timer_res = unsafe { SetTimer(ear_tab_hwnd, TIMER_SAFETY_POLL_ID, SAFETY_POLL_INTERVAL_MS, None) };
    let mut timer = TimerGuard {
        hwnd: ear_tab_hwnd,
        id: TIMER_SAFETY_POLL_ID,
        active: timer_res != 0,
    };

    let mut state = OverlayState {
        target_hwnd: config.target_hwnd,
        border_hwnd,
        ear_tab_hwnd,
        border_style: BorderStyle::new(config.border_visible, config.border_width_px),
        control,
        tracker_signals,
        cmd_queue,
        last_bounds: None,
        last_border_rect: None,
        last_border_style: None,
        last_tab_rect: None,
        last_tab_docked_right: None,
        last_tab_dpi: None,
        last_tab_hovered: None,
        tab_hovered: false,
        tracking_mouse_leave: false,
        exiting: false,
        window_closed_emitted: false,
    };

    // Perform initial render + Z-order placement before pumping messages.
    state.sync_overlay(&mut timer, false);

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0).0 > 0 } {
        match msg.message {
            WM_APP_CONTROL_CMD => {
                state.drain_commands(&mut timer);
            }
            WM_APP_TRACKER_EVENT => {
                state.tracker_signals.sync_pending.swap(false, Ordering::SeqCst);
                state.sync_overlay(&mut timer, true);
            }
            WM_TIMER if msg.wParam.0 == TIMER_SAFETY_POLL_ID => {
                state.sync_overlay(&mut timer, true);
            }
            WM_LBUTTONUP if msg.hwnd == ear_tab_hwnd => {
                if !state.exiting && is_window_alive(state.target_hwnd) {
                    state.control.emit_event(RunnerEventPayload::EarTabClicked);
                }
            }
            WM_MOUSEMOVE if msg.hwnd == ear_tab_hwnd => {
                if !state.tracking_mouse_leave {
                    arm_mouse_leave(ear_tab_hwnd);
                    state.tracking_mouse_leave = true;
                }
                if !state.tab_hovered {
                    state.tab_hovered = true;
                    state.sync_overlay(&mut timer, false);
                }
            }
            WM_MOUSELEAVE if msg.hwnd == ear_tab_hwnd => {
                state.tracking_mouse_leave = false;
                if state.tab_hovered {
                    state.tab_hovered = false;
                    state.sync_overlay(&mut timer, false);
                }
            }
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }

    timer.stop();
    tracker.stop();
    drop(border_guard);
    drop(ear_tab_guard);

    // Drain any commands enqueued during shutdown so callers never wait on a dropped reply channel.
    {
        let mut queue = state.cmd_queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.clear();
    }
    state.control.finish();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiply_rgba_computes_bgra_terracotta_alpha_230() {
        let px = premultiply_rgba(0xB8, 0x4A, 0x27, 230);
        assert_eq!(px, [35, 67, 166, 230]);
    }

    #[test]
    fn paint_border_leaves_interior_transparent_and_draws_outer_edges() {
        let w = 10u32;
        let h = 8u32;
        let mut buf = vec![0u8; (w * h * 4) as usize];
        paint_border_bgra(&mut buf, w, h, 2);

        let expected = premultiply_rgba(TERRACOTTA_R, TERRACOTTA_G, TERRACOTTA_B, TERRACOTTA_ALPHA);
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let px = &buf[idx..idx + 4];
                let on_edge = x < 2 || x >= w - 2 || y < 2 || y >= h - 2;
                if on_edge {
                    assert_eq!(px, expected, "edge pixel ({x},{y}) mismatch");
                } else {
                    assert_eq!(px, [0, 0, 0, 0], "interior pixel ({x},{y}) not transparent");
                }
            }
        }
    }

    #[test]
    fn ear_tab_docks_right_and_flips_left_near_work_area_edge() {
        let work = RectPx {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 800,
        };
        let target_center = RectPx {
            left: 200,
            top: 100,
            right: 600,
            bottom: 500,
        };
        let (tab_right, docked_right) = compute_ear_tab_rect(target_center, work, 96);
        assert!(docked_right);
        assert_eq!(tab_right.left, target_center.right);
        assert_eq!(tab_right.width(), 20);
        assert_eq!(tab_right.height(), 60);

        let target_near_edge = RectPx {
            left: 500,
            top: 100,
            right: 990,
            bottom: 500,
        };
        let (tab_left, docked_right_edge) = compute_ear_tab_rect(target_near_edge, work, 96);
        assert!(!docked_right_edge);
        assert_eq!(tab_left.right, target_near_edge.left);
        assert_eq!(tab_left.width(), 20);
    }

    #[test]
    fn ear_tab_scales_with_dpi() {
        let work = RectPx {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        let target = RectPx {
            left: 200,
            top: 200,
            right: 1200,
            bottom: 900,
        };
        let (tab_150, docked) = compute_ear_tab_rect(target, work, 144);
        assert!(docked);
        assert_eq!(tab_150.width(), 30);
        assert_eq!(tab_150.height(), 90);
    }

    #[test]
    fn update_planners_use_move_only_for_pure_translation_and_repaint_on_visual_changes() {
        let rect_a = RectPx {
            left: 100,
            top: 120,
            right: 500,
            bottom: 420,
        };
        let rect_moved = RectPx {
            left: 101,
            top: 125,
            right: 501,
            bottom: 425,
        };
        let rect_resized = RectPx {
            left: 101,
            top: 125,
            right: 521,
            bottom: 425,
        };
        let style_2 = BorderStyle::new(true, 2);
        let style_3 = BorderStyle::new(true, 3);

        // Border planner
        assert_eq!(
            plan_border_update(None, None, rect_a, style_2),
            LayeredUpdateAction::Repaint
        );
        assert_eq!(
            plan_border_update(Some(rect_a), Some(style_2), rect_a, style_2),
            LayeredUpdateAction::Noop
        );
        assert_eq!(
            plan_border_update(Some(rect_a), Some(style_2), rect_moved, style_2),
            LayeredUpdateAction::MoveOnly
        );
        assert_eq!(
            plan_border_update(Some(rect_moved), Some(style_2), rect_resized, style_2),
            LayeredUpdateAction::Repaint
        );
        assert_eq!(
            plan_border_update(Some(rect_moved), Some(style_2), rect_moved, style_3),
            LayeredUpdateAction::Repaint
        );
        assert_eq!(
            plan_border_update(Some(rect_moved), None, rect_moved, style_2),
            LayeredUpdateAction::Repaint
        );

        // Ear-tab planner
        let tab_a = RectPx {
            left: 500,
            top: 240,
            right: 520,
            bottom: 300,
        };
        let tab_moved = RectPx {
            left: 501,
            top: 245,
            right: 521,
            bottom: 305,
        };
        let tab_resized = RectPx {
            left: 501,
            top: 245,
            right: 531,
            bottom: 335,
        };

        assert_eq!(
            plan_ear_tab_update(None, None, None, None, tab_a, true, 96, false),
            LayeredUpdateAction::Repaint
        );
        assert_eq!(
            plan_ear_tab_update(
                Some(tab_a),
                Some(true),
                Some(96),
                Some(false),
                tab_a,
                true,
                96,
                false
            ),
            LayeredUpdateAction::Noop
        );
        assert_eq!(
            plan_ear_tab_update(
                Some(tab_a),
                Some(true),
                Some(96),
                Some(false),
                tab_moved,
                true,
                96,
                false
            ),
            LayeredUpdateAction::MoveOnly
        );
        assert_eq!(
            plan_ear_tab_update(
                Some(tab_moved),
                Some(true),
                Some(96),
                Some(false),
                tab_resized,
                true,
                96,
                false
            ),
            LayeredUpdateAction::Repaint
        );
        assert_eq!(
            plan_ear_tab_update(
                Some(tab_moved),
                Some(true),
                Some(96),
                Some(false),
                tab_moved,
                false,
                96,
                false
            ),
            LayeredUpdateAction::Repaint
        );
        assert_eq!(
            plan_ear_tab_update(
                Some(tab_moved),
                Some(true),
                Some(96),
                Some(false),
                tab_moved,
                true,
                144,
                false
            ),
            LayeredUpdateAction::Repaint
        );
        assert_eq!(
            plan_ear_tab_update(
                Some(tab_moved),
                Some(true),
                Some(96),
                Some(false),
                tab_moved,
                true,
                96,
                true
            ),
            LayeredUpdateAction::Repaint
        );
    }
}
