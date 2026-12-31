use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::mem::{size_of, transmute};
use windows::core::{s, w};
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DEFAULT, DWMWCP_ROUND, DWMWCP_ROUNDSMALL, DWM_SYSTEMBACKDROP_TYPE,
    DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::WindowsAndMessaging::IsWindow;

const WIN11_22H2_BUILD: u32 = 22621;

/// Requested Windows 11 DWM backdrop material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackdropKind {
    Acrylic,
    Mica,
    None,
}

/// Requested Windows 11 DWM window corner preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowCornerStyle {
    Round,
    RoundSmall,
    Default,
}

/// Whether the host Windows build supports native DWM backdrop attributes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowsBackdropSupport {
    Win11Backdrop,
    Win10Fallback,
}

#[repr(C)]
struct OsVersionInfoW {
    os_version_info_size: u32,
    major_version: u32,
    minor_version: u32,
    build_number: u32,
    platform_id: u32,
    csd_version: [u16; 128],
}

type RtlGetVersionFn = unsafe extern "system" fn(*mut OsVersionInfoW) -> i32;

/// Queries the real Windows OS build number via `RtlGetVersion` in `ntdll.dll`.
pub fn detect_windows_build() -> u32 {
    unsafe {
        let Ok(ntdll) = GetModuleHandleW(w!("ntdll.dll")) else {
            return 0;
        };
        let Some(proc) = GetProcAddress(ntdll, s!("RtlGetVersion")) else {
            return 0;
        };
        let rtl_get_version: RtlGetVersionFn = transmute(proc);
        let mut info = OsVersionInfoW {
            os_version_info_size: size_of::<OsVersionInfoW>() as u32,
            major_version: 0,
            minor_version: 0,
            build_number: 0,
            platform_id: 0,
            csd_version: [0; 128],
        };
        if rtl_get_version(&mut info) == 0 {
            info.build_number
        } else {
            0
        }
    }
}

/// Maps a Windows build number to native Win11 backdrop support (`>= 22621`) or Win10 fallback.
pub fn backdrop_support_for_build(build: u32) -> WindowsBackdropSupport {
    if build >= WIN11_22H2_BUILD {
        WindowsBackdropSupport::Win11Backdrop
    } else {
        WindowsBackdropSupport::Win10Fallback
    }
}

/// Applies immersive dark mode, rounded corners, and system backdrop on Windows 11 22H2+.
///
/// Safely acts as a no-op on Windows 10 / builds below `22621` or invalid window handles.
pub fn apply_window_backdrop(
    hwnd: isize,
    kind: BackdropKind,
    corners: WindowCornerStyle,
    dark_mode: bool,
) -> WindowsBackdropSupport {
    let support = backdrop_support_for_build(detect_windows_build());
    if hwnd == 0 || support == WindowsBackdropSupport::Win10Fallback {
        return support;
    }

    let handle = HWND(hwnd as *mut c_void);
    if !unsafe { IsWindow(handle).as_bool() } {
        return support;
    }

    let dark_val = BOOL::from(dark_mode);
    let corner_val: DWM_WINDOW_CORNER_PREFERENCE = match corners {
        WindowCornerStyle::Round => DWMWCP_ROUND,
        WindowCornerStyle::RoundSmall => DWMWCP_ROUNDSMALL,
        WindowCornerStyle::Default => DWMWCP_DEFAULT,
    };
    let backdrop_val: DWM_SYSTEMBACKDROP_TYPE = match kind {
        BackdropKind::Acrylic => DWMSBT_TRANSIENTWINDOW,
        BackdropKind::Mica => DWMSBT_MAINWINDOW,
        BackdropKind::None => DWMSBT_NONE,
    };

    unsafe {
        let _ = DwmSetWindowAttribute(
            handle,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_val as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            handle,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_val as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            handle,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&backdrop_val as *const DWM_SYSTEMBACKDROP_TYPE).cast(),
            size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        );
    }

    support
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win11_build_threshold_selects_native_backdrop_and_win10_falls_back() {
        assert_eq!(
            backdrop_support_for_build(22621),
            WindowsBackdropSupport::Win11Backdrop
        );
        assert_eq!(
            backdrop_support_for_build(26100),
            WindowsBackdropSupport::Win11Backdrop
        );
        assert_eq!(
            backdrop_support_for_build(19045),
            WindowsBackdropSupport::Win10Fallback
        );
        assert_eq!(
            backdrop_support_for_build(22000),
            WindowsBackdropSupport::Win10Fallback
        );
        assert!(detect_windows_build() >= 18362);
    }
}
