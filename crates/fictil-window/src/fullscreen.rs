use crate::geometry::RectPx;
use std::mem::size_of;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
};

const FULLSCREEN_TOLERANCE_PX: i32 = 2;

/// Pure input snapshot used to evaluate fullscreen occlusion deterministically.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FullscreenCheckInputs {
    pub notification_state_fullscreen: bool,
    pub foreground_hwnd: isize,
    pub own_pid: u32,
    pub foreground_pid: u32,
    pub foreground_rect: Option<RectPx>,
    pub monitor_rect: Option<RectPx>,
    pub foreground_is_shell: bool,
}

/// Evaluates whether an external app is occluding the screen in fullscreen mode.
///
/// Always ignores windows owned by `own_pid` and Windows desktop shell surfaces (`Progman`/`WorkerW`).
pub fn is_fullscreen_occlusion(inputs: &FullscreenCheckInputs) -> bool {
    if inputs.foreground_hwnd != 0
        && (inputs.foreground_pid == inputs.own_pid || inputs.foreground_is_shell)
    {
        return false;
    }

    if inputs.notification_state_fullscreen {
        return true;
    }

    let (Some(fg), Some(mon)) = (inputs.foreground_rect, inputs.monitor_rect) else {
        return false;
    };
    if !fg.is_valid() || !mon.is_valid() {
        return false;
    }

    fg.left <= mon.left.saturating_add(FULLSCREEN_TOLERANCE_PX)
        && fg.top <= mon.top.saturating_add(FULLSCREEN_TOLERANCE_PX)
        && fg.right >= mon.right.saturating_sub(FULLSCREEN_TOLERANCE_PX)
        && fg.bottom >= mon.bottom.saturating_sub(FULLSCREEN_TOLERANCE_PX)
}

/// Detects whether an external fullscreen app or presentation mode is currently active.
pub fn detect_fullscreen_occlusion(own_pid: u32) -> bool {
    let notification_state_fullscreen = unsafe { SHQueryUserNotificationState() }.is_ok_and(|state| {
        matches!(
            state,
            QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE
        )
    });

    let hwnd = unsafe { GetForegroundWindow() };
    let mut foreground_pid = 0u32;
    let mut foreground_is_shell = false;
    let mut foreground_rect = None;
    let mut monitor_rect = None;

    if !hwnd.0.is_null() {
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut foreground_pid)) };

        let mut class_buf = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, &mut class_buf) };
        if len > 0 {
            let class_name = String::from_utf16_lossy(&class_buf[..len as usize]);
            foreground_is_shell = matches!(class_name.as_str(), "Progman" | "WorkerW");
        }

        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
            foreground_rect = Some(RectPx::from(rect));
        }

        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if !monitor.is_invalid() {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetMonitorInfoW(monitor, &mut info).as_bool() } {
                monitor_rect = Some(RectPx::from(info.rcMonitor));
            }
        }
    }

    is_fullscreen_occlusion(&FullscreenCheckInputs {
        notification_state_fullscreen,
        foreground_hwnd: hwnd.0 as isize,
        own_pid,
        foreground_pid,
        foreground_rect,
        monitor_rect,
        foreground_is_shell,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_occlusion_ignores_own_pid_and_desktop_shell_but_detects_external_fullscreen() {
        let monitor = RectPx {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };

        // Own PID must never trigger fullscreen occlusion, even when matching monitor bounds or busy state.
        let own = FullscreenCheckInputs {
            notification_state_fullscreen: true,
            foreground_hwnd: 101,
            own_pid: 4242,
            foreground_pid: 4242,
            foreground_rect: Some(monitor),
            monitor_rect: Some(monitor),
            foreground_is_shell: false,
        };
        assert!(!is_fullscreen_occlusion(&own));

        // Desktop shell (Progman/WorkerW) must never trigger fullscreen occlusion.
        let shell = FullscreenCheckInputs {
            notification_state_fullscreen: true,
            foreground_hwnd: 102,
            own_pid: 4242,
            foreground_pid: 1000,
            foreground_rect: Some(monitor),
            monitor_rect: Some(monitor),
            foreground_is_shell: true,
        };
        assert!(!is_fullscreen_occlusion(&shell));

        // Windowed external app must return false.
        let windowed = FullscreenCheckInputs {
            notification_state_fullscreen: false,
            foreground_hwnd: 103,
            own_pid: 4242,
            foreground_pid: 9001,
            foreground_rect: Some(RectPx {
                left: 100,
                top: 100,
                right: 1200,
                bottom: 800,
            }),
            monitor_rect: Some(monitor),
            foreground_is_shell: false,
        };
        assert!(!is_fullscreen_occlusion(&windowed));

        // External app covering monitor within 2px tolerance must return true.
        let near_full = FullscreenCheckInputs {
            notification_state_fullscreen: false,
            foreground_hwnd: 104,
            own_pid: 4242,
            foreground_pid: 9002,
            foreground_rect: Some(RectPx {
                left: 2,
                top: 2,
                right: 1918,
                bottom: 1078,
            }),
            monitor_rect: Some(monitor),
            foreground_is_shell: false,
        };
        assert!(is_fullscreen_occlusion(&near_full));

        // Notification state fullscreen with external foreground must return true.
        let notif = FullscreenCheckInputs {
            notification_state_fullscreen: true,
            foreground_hwnd: 105,
            own_pid: 4242,
            foreground_pid: 9003,
            foreground_rect: None,
            monitor_rect: Some(monitor),
            foreground_is_shell: false,
        };
        assert!(is_fullscreen_occlusion(&notif));
    }
}
