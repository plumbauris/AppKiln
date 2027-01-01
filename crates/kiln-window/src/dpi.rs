use crate::bridge::WindowError;
use crate::geometry::{is_rect_within_tolerance, RectPx, SavedWindowPlacement};
use std::ffi::c_void;
use std::mem::size_of;
use windows::Win32::Foundation::{BOOL, ERROR_ACCESS_DENIED, HWND, LPARAM, POINT, RECT, TRUE};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed, SetWindowPlacement,
    SetWindowPos, ShowWindow, GWL_EXSTYLE, GW_OWNER, SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE,
    WINDOWPLACEMENT, WINDOWPLACEMENT_FLAGS, WS_EX_TOOLWINDOW,
};

const DEFAULT_DPI: u32 = 96;

/// Enables Per-Monitor V2 DPI awareness for the current process.
///
/// Returns `true` when Per-Monitor V2 is enabled or already set (`ERROR_ACCESS_DENIED`).
pub fn enable_per_monitor_v2_dpi() -> bool {
    match unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } {
        Ok(()) => true,
        Err(err) => err.code() == ERROR_ACCESS_DENIED.to_hresult(),
    }
}

/// Returns the DPI for `hwnd`, defaulting to `96` if the handle is invalid or reports zero.
pub fn get_window_dpi(hwnd: usize) -> u32 {
    if hwnd == 0 {
        return DEFAULT_DPI;
    }
    let dpi = unsafe { GetDpiForWindow(HWND(hwnd as *mut c_void)) };
    if dpi == 0 {
        DEFAULT_DPI
    } else {
        dpi
    }
}

/// Queries the visible frame bounds via `DWMWA_EXTENDED_FRAME_BOUNDS`, falling back to `GetWindowRect`.
pub fn get_extended_frame_bounds(hwnd: usize) -> Result<RectPx, WindowError> {
    if hwnd == 0 {
        return Err(WindowError::InvalidWindowHandle(0));
    }
    let handle = HWND(hwnd as *mut c_void);
    if !unsafe { IsWindow(handle).as_bool() } {
        return Err(WindowError::InvalidWindowHandle(hwnd));
    }

    let mut rect = RECT::default();
    let dwm_res = unsafe {
        DwmGetWindowAttribute(
            handle,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if dwm_res.is_ok() {
        return Ok(RectPx::from(rect));
    }

    unsafe { GetWindowRect(handle, &mut rect) }.map_err(|source| WindowError::Win32 {
        context: "GetWindowRect",
        source,
    })?;
    Ok(RectPx::from(rect))
}

/// Returns the work area (`rcWork`, excluding taskbar/docked appbars) for the monitor containing `hwnd`.
pub fn get_monitor_work_area(hwnd: usize) -> Result<RectPx, WindowError> {
    if hwnd == 0 {
        return Err(WindowError::InvalidWindowHandle(0));
    }
    let handle = HWND(hwnd as *mut c_void);
    if !unsafe { IsWindow(handle).as_bool() } {
        return Err(WindowError::InvalidWindowHandle(hwnd));
    }

    let monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_invalid() {
        return Err(WindowError::Bridge(
            "MonitorFromWindow returned an invalid handle".into(),
        ));
    }

    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info).as_bool() } {
        return Err(WindowError::Win32 {
            context: "GetMonitorInfoW",
            source: windows::core::Error::from_win32(),
        });
    }
    Ok(RectPx::from(info.rcWork))
}

/// Returns `true` if `hwnd` is a visible, uncloaked, non-tool, non-console window with non-zero size.
pub(crate) fn is_candidate_app_window(hwnd: HWND) -> Option<(bool, i64)> {
    unsafe {
        if !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return None;
        }

        let mut cloaked: u32 = 0;
        let cloak_res = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        );
        if cloak_res.is_ok() && cloaked != 0 {
            return None;
        }

        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return None;
        }

        let is_unowned = GetWindow(hwnd, GW_OWNER).map_or(true, |owner| owner.0.is_null());

        let mut class_buf = [0u16; 64];
        let len = GetClassNameW(hwnd, &mut class_buf);
        if len > 0 {
            let class_name = String::from_utf16_lossy(&class_buf[..len as usize]);
            if class_name == "ConsoleWindowClass" {
                return None;
            }
        }

        let bounds = get_extended_frame_bounds(hwnd.0 as usize).ok()?;
        if !bounds.is_valid() {
            return None;
        }
        let area = i64::from(bounds.width()) * i64::from(bounds.height());
        Some((is_unowned, area))
    }
}

struct EnumState<'a> {
    pids: &'a [u32],
    best: Option<(usize, bool, i64)>,
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam.0 as *mut EnumState<'_>);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if !state.pids.contains(&pid) {
        return TRUE;
    }

    if let Some((is_unowned, area)) = is_candidate_app_window(hwnd) {
        let replace = match state.best {
            None => true,
            Some((_, best_unowned, best_area)) => (is_unowned, area) > (best_unowned, best_area),
        };
        if replace {
            state.best = Some((hwnd.0 as usize, is_unowned, area));
        }
    }
    TRUE
}

/// Finds the primary visible top-level window belonging to any PID in `pids`.
///
/// Skips invisible windows, DWM-cloaked windows, tool windows, and `ConsoleWindowClass`,
/// preferring unowned windows and then largest visible area.
pub fn find_top_level_window_for_pids(pids: &[u32]) -> Option<usize> {
    if pids.is_empty() {
        return None;
    }
    let mut state = EnumState { pids, best: None };
    let _ = unsafe { EnumWindows(Some(enum_windows_proc), LPARAM((&mut state as *mut _) as isize)) };
    state.best.map(|(hwnd, _, _)| hwnd)
}

/// Returns `true` when `hwnd` is a valid, currently maximized top-level window.
pub fn is_window_maximized(hwnd: usize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let handle = HWND(hwnd as *mut c_void);
    unsafe { IsWindow(handle).as_bool() && IsZoomed(handle).as_bool() }
}

/// Captures `GetWindowPlacement`, owning PID, and current extended frame bounds for `hwnd`.
pub fn capture_window_placement(hwnd: usize) -> Option<SavedWindowPlacement> {
    if hwnd == 0 {
        return None;
    }
    let handle = HWND(hwnd as *mut c_void);
    unsafe {
        if !IsWindow(handle).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(handle, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let mut wp = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if GetWindowPlacement(handle, &mut wp).is_err() {
            return None;
        }
        let bounds = get_extended_frame_bounds(hwnd).ok()?;
        Some(SavedWindowPlacement {
            hwnd,
            pid,
            flags: wp.flags.0,
            show_cmd: wp.showCmd,
            min_position: (wp.ptMinPosition.x, wp.ptMinPosition.y),
            max_position: (wp.ptMaxPosition.x, wp.ptMaxPosition.y),
            normal_rect: RectPx::from(wp.rcNormalPosition),
            tiled_target_rect: bounds,
        })
    }
}

/// Moves and resizes `hwnd` (verified against `expected_pid`) to visually match `target_rect`.
///
/// If the target window is currently maximized, gently restores it with `ShowWindow(SW_RESTORE)`
/// first and compensates for Windows invisible DWM resize borders so its visible frame aligns
/// flush with `target_rect`. Returns the settled extended frame bounds on success.
pub fn apply_tiled_target_rect(
    hwnd: usize,
    expected_pid: u32,
    target_rect: RectPx,
) -> Option<RectPx> {
    if hwnd == 0 || expected_pid == 0 || !target_rect.is_valid() {
        return None;
    }
    let handle = HWND(hwnd as *mut c_void);
    unsafe {
        if !IsWindow(handle).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(handle, Some(&mut pid));
        if pid != expected_pid {
            return None;
        }
        if IsZoomed(handle).as_bool() {
            let _ = ShowWindow(handle, SW_RESTORE);
        }

        // Compensate for invisible DWM drop-shadow/resize borders on standard overlapped frames.
        let mut win_rect = RECT::default();
        let adjusted = if GetWindowRect(handle, &mut win_rect).is_ok() {
            if let Ok(ext) = get_extended_frame_bounds(hwnd) {
                let inset_l = (ext.left - win_rect.left).clamp(0, 32);
                let inset_t = (ext.top - win_rect.top).clamp(0, 32);
                let inset_r = (win_rect.right - ext.right).clamp(0, 32);
                let inset_b = (win_rect.bottom - ext.bottom).clamp(0, 32);
                RectPx {
                    left: target_rect.left.saturating_sub(inset_l),
                    top: target_rect.top.saturating_sub(inset_t),
                    right: target_rect.right.saturating_add(inset_r),
                    bottom: target_rect.bottom.saturating_add(inset_b),
                }
            } else {
                target_rect
            }
        } else {
            target_rect
        };

        if SetWindowPos(
            handle,
            None,
            adjusted.left,
            adjusted.top,
            adjusted.width(),
            adjusted.height(),
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .is_err()
        {
            return None;
        }

        get_extended_frame_bounds(hwnd).ok().or(Some(target_rect))
    }
}

/// Safely restores a previously auto-tiled window using `SetWindowPlacement` if and only if:
/// - `saved.hwnd` is still valid and belongs to `saved.pid`;
/// - the window was not minimized or re-maximized by the user;
/// - its current extended frame bounds remain within `tolerance_px` of `saved.tiled_target_rect`.
///
/// Returns `true` when `SetWindowPlacement` ran and succeeded, `false` when skipped or failed.
pub fn restore_window_placement_if_unmoved(
    saved: &SavedWindowPlacement,
    tolerance_px: i32,
) -> bool {
    if saved.hwnd == 0 || saved.pid == 0 {
        return false;
    }
    let handle = HWND(saved.hwnd as *mut c_void);
    unsafe {
        if !IsWindow(handle).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(handle, Some(&mut pid));
        if pid != saved.pid {
            return false;
        }
        if IsIconic(handle).as_bool() || IsZoomed(handle).as_bool() {
            return false;
        }
        let Ok(current_bounds) = get_extended_frame_bounds(saved.hwnd) else {
            return false;
        };
        if !is_rect_within_tolerance(current_bounds, saved.tiled_target_rect, tolerance_px) {
            return false;
        }

        let wp = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            flags: WINDOWPLACEMENT_FLAGS(saved.flags),
            showCmd: saved.show_cmd,
            ptMinPosition: POINT {
                x: saved.min_position.0,
                y: saved.min_position.1,
            },
            ptMaxPosition: POINT {
                x: saved.max_position.0,
                y: saved.max_position.1,
            },
            rcNormalPosition: RECT {
                left: saved.normal_rect.left,
                top: saved.normal_rect.top,
                right: saved.normal_rect.right,
                bottom: saved.normal_rect.bottom,
            },
        };
        SetWindowPlacement(handle, &wp).is_ok()
    }
}
