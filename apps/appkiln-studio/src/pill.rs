use crate::commands::StudioState;
use kiln_core::Settings;
use kiln_ipc::{studio_message_window_class, STUDIO_WM_QUIT, STUDIO_WM_SHOW_MAIN};
use kiln_window::{
    apply_window_backdrop, backdrop_support_for_build, compute_pill_dock_rect,
    detect_fullscreen_occlusion, detect_windows_build, get_monitor_work_area, get_window_dpi,
    BackdropKind, PillVisualState, RectPx, WindowCornerStyle, WindowsBackdropSupport,
};
use serde::Serialize;
use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex as StdMutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN, VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT,
    VK_LEFT, VK_NEXT, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7,
    VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT,
    VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowExW, GetMessageW,
    GetWindowLongPtrW, KillTimer, PostMessageW, PostQuitMessage, RegisterClassW, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, UnregisterClassW,
    EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE, HWND_MESSAGE, HWND_TOPMOST, MSG, SPI_SETDESKWALLPAPER,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE,
    SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WINDOW_STYLE, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_APP, WM_CLOSE, WM_DESTROY, WM_DWMCOLORIZATIONCOLORCHANGED,
    WM_HOTKEY, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW,
};

pub const PILL_WINDOW_LABEL: &str = "pill";
pub const EVENT_PILL_STATE: &str = "kiln://pill-state";
pub const EVENT_THEME_UPDATED: &str = "kiln://theme-updated";
pub const BLUR_COLLAPSE_DEBOUNCE_MS: u64 = 120;

const THEME_REFRESH_DEBOUNCE_MS: u64 = 250;
const FULLSCREEN_TIMER_MS: u32 = 1500;
const PILL_HOTKEY_ID: i32 = 0x4B49;
const FULLSCREEN_TIMER_ID: usize = 0x4B50;
const WM_APP_SHOW_STUDIO: u32 = STUDIO_WM_SHOW_MAIN;
const WM_APP_UPDATE_HOTKEY: u32 = WM_APP + 2;
const WM_APP_UPDATE_WATCHERS: u32 = WM_APP + 3;
const WM_APP_CHECK_FULLSCREEN: u32 = WM_APP + 4;
const WM_APP_SHUTDOWN: u32 = WM_APP + 5;

const _: () = assert!(STUDIO_WM_SHOW_MAIN == WM_APP + 1);
const _: () = assert!(STUDIO_WM_QUIT != WM_APP_SHOW_STUDIO);
const _: () = assert!(STUDIO_WM_QUIT != WM_APP_UPDATE_HOTKEY);
const _: () = assert!(STUDIO_WM_QUIT != WM_APP_UPDATE_WATCHERS);
const _: () = assert!(STUDIO_WM_QUIT != WM_APP_CHECK_FULLSCREEN);
const _: () = assert!(STUDIO_WM_QUIT != WM_APP_SHUTDOWN);
const MAX_SETTING_CHANGE_WCHARS: usize = 64;
const FALLBACK_WORK_AREA: RectPx = RectPx {
    left: 0,
    top: 0,
    right: 1920,
    bottom: 1040,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub modifiers: u32,
    pub vk: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PillStateSnapshot {
    pub visible: bool,
    pub expanded: bool,
    pub auto_hide: bool,
    pub edge_collapsed: bool,
    pub fullscreen_hidden: bool,
    pub hotkey: String,
    pub hotkey_registered: bool,
    pub backdrop_support: WindowsBackdropSupport,
}

#[derive(Debug, Clone)]
pub struct PillStateMachine {
    enabled: bool,
    visible: bool,
    expanded: bool,
    auto_hide: bool,
    edge_collapsed: bool,
    hover_revealed: bool,
    fullscreen_hidden: bool,
    hotkey: String,
    hotkey_registered: bool,
    backdrop_support: WindowsBackdropSupport,
}

impl PillStateMachine {
    pub fn new(hotkey: String, auto_hide: bool, backdrop_support: WindowsBackdropSupport) -> Self {
        Self {
            enabled: false,
            visible: false,
            expanded: false,
            auto_hide,
            edge_collapsed: false,
            hover_revealed: false,
            fullscreen_hidden: false,
            hotkey,
            hotkey_registered: false,
            backdrop_support,
        }
    }

    pub fn snapshot(&self) -> PillStateSnapshot {
        PillStateSnapshot {
            visible: self.visible,
            expanded: self.expanded,
            auto_hide: self.auto_hide,
            edge_collapsed: self.edge_collapsed,
            fullscreen_hidden: self.fullscreen_hidden,
            hotkey: self.hotkey.clone(),
            hotkey_registered: self.hotkey_registered,
            backdrop_support: self.backdrop_support,
        }
    }

    pub fn visual_state(&self) -> PillVisualState {
        if self.expanded {
            PillVisualState::Expanded
        } else if self.edge_collapsed {
            PillVisualState::AutoHiddenEdge
        } else {
            PillVisualState::Collapsed
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if enabled {
            self.visible = !self.fullscreen_hidden;
            self.edge_collapsed = self.auto_hide && !self.expanded && !self.hover_revealed;
        } else {
            self.visible = false;
            self.expanded = false;
            self.hover_revealed = false;
            self.edge_collapsed = false;
            self.fullscreen_hidden = false;
            self.hotkey_registered = false;
        }
    }

    pub fn set_auto_hide(&mut self, auto_hide: bool) {
        self.auto_hide = auto_hide;
        if !auto_hide {
            self.edge_collapsed = false;
        } else if self.enabled && !self.expanded && !self.hover_revealed {
            self.edge_collapsed = true;
        }
    }

    pub fn set_hotkey(&mut self, hotkey: String) -> bool {
        if self.hotkey == hotkey {
            return false;
        }
        self.hotkey = hotkey;
        true
    }

    pub fn set_hotkey_registered(&mut self, registered: bool) -> bool {
        if self.hotkey_registered == registered {
            return false;
        }
        self.hotkey_registered = registered;
        true
    }

    pub fn set_backdrop_support(&mut self, support: WindowsBackdropSupport) {
        self.backdrop_support = support;
    }

    pub fn set_expanded(&mut self, expanded: bool) -> bool {
        if expanded {
            if !self.enabled || self.fullscreen_hidden || self.expanded {
                return false;
            }
            self.expanded = true;
            self.edge_collapsed = false;
            self.hover_revealed = false;
            self.visible = true;
            true
        } else {
            let next_edge = self.enabled && self.auto_hide && !self.hover_revealed;
            let changed = self.expanded || self.edge_collapsed != next_edge;
            self.expanded = false;
            self.edge_collapsed = next_edge;
            changed
        }
    }

    pub fn toggle_expanded(&mut self) -> bool {
        self.set_expanded(!self.expanded)
    }

    pub fn set_hover_revealed(&mut self, revealed: bool) -> bool {
        if self.hover_revealed == revealed {
            return false;
        }
        self.hover_revealed = revealed;
        if !self.expanded && self.enabled {
            let next_edge = self.auto_hide && !revealed;
            let changed = self.edge_collapsed != next_edge;
            self.edge_collapsed = next_edge;
            return changed;
        }
        false
    }

    pub fn set_fullscreen_hidden(&mut self, hidden: bool) -> bool {
        let was_visible = self.visible;
        let was_hidden = self.fullscreen_hidden;
        let was_expanded = self.expanded;
        let was_edge = self.edge_collapsed;
        self.fullscreen_hidden = hidden;
        if hidden {
            self.visible = false;
            self.expanded = false;
            self.hover_revealed = false;
            self.edge_collapsed = false;
        } else {
            self.visible = self.enabled;
            self.edge_collapsed = self.enabled && self.auto_hide && !self.expanded && !self.hover_revealed;
        }
        was_visible != self.visible
            || was_hidden != self.fullscreen_hidden
            || was_expanded != self.expanded
            || was_edge != self.edge_collapsed
    }

    pub fn should_collapse_on_blur(&self, elapsed_since_expand_ms: u128) -> bool {
        self.expanded && elapsed_since_expand_ms >= u128::from(BLUR_COLLAPSE_DEBOUNCE_MS)
    }
}

/// Parses a human-readable global hotkey string such as `"Alt+Shift+K"`.
///
/// Rejects empty strings, empty tokens, duplicate modifiers, missing modifiers,
/// multiple keys, and unknown key/modifier names.
pub fn parse_hotkey(spec: &str) -> Result<ParsedHotkey, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("hotkey string must not be empty".to_string());
    }

    let mut modifiers = 0u32;
    let mut vk: Option<u32> = None;

    for raw_part in trimmed.split('+') {
        let part = raw_part.trim();
        if part.is_empty() {
            return Err(format!("hotkey '{spec}' contains an empty token"));
        }
        let lower = part.to_ascii_lowercase();
        let mod_flag = match lower.as_str() {
            "alt" => Some(MOD_ALT.0),
            "ctrl" | "control" => Some(MOD_CONTROL.0),
            "shift" => Some(MOD_SHIFT.0),
            "win" | "windows" | "meta" => Some(MOD_WIN.0),
            _ => None,
        };
        if let Some(flag) = mod_flag {
            if (modifiers & flag) != 0 {
                return Err(format!("hotkey '{spec}' repeats modifier '{part}'"));
            }
            modifiers |= flag;
            continue;
        }

        if vk.is_some() {
            return Err(format!("hotkey '{spec}' specifies more than one key"));
        }
        vk = Some(parse_virtual_key(&lower).ok_or_else(|| {
            format!("hotkey '{spec}' contains unknown modifier or key '{part}'")
        })?);
    }

    if modifiers == 0 {
        return Err(format!(
            "hotkey '{spec}' must include at least one modifier (Alt, Ctrl, Shift, or Win)"
        ));
    }
    let key = vk.ok_or_else(|| format!("hotkey '{spec}' is missing a trigger key"))?;

    Ok(ParsedHotkey { modifiers, vk: key })
}

fn parse_virtual_key(lower: &str) -> Option<u32> {
    if lower.len() == 1 {
        let b = lower.as_bytes()[0];
        if b.is_ascii_lowercase() {
            return Some(u32::from(b.to_ascii_uppercase()));
        }
        if b.is_ascii_digit() {
            return Some(u32::from(b));
        }
    }

    if let Some(rest) = lower.strip_prefix('f') {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(num) = rest.parse::<u32>() {
                if (1..=24).contains(&num) {
                    return Some(u32::from(VK_F1.0) + (num - 1));
                }
            }
        }
    }

    let code = match lower {
        "space" => VK_SPACE.0,
        "tab" => VK_TAB.0,
        "enter" | "return" => VK_RETURN.0,
        "esc" | "escape" => VK_ESCAPE.0,
        "backspace" => VK_BACK.0,
        "delete" | "del" => VK_DELETE.0,
        "insert" | "ins" => VK_INSERT.0,
        "home" => VK_HOME.0,
        "end" => VK_END.0,
        "pageup" | "pgup" => VK_PRIOR.0,
        "pagedown" | "pgdn" => VK_NEXT.0,
        "up" => VK_UP.0,
        "down" => VK_DOWN.0,
        "left" => VK_LEFT.0,
        "right" => VK_RIGHT.0,
        "backquote" | "grave" | "tilde" | "`" => VK_OEM_3.0,
        "minus" | "-" => VK_OEM_MINUS.0,
        "equal" | "=" => VK_OEM_PLUS.0,
        "comma" | "," => VK_OEM_COMMA.0,
        "period" | "." => VK_OEM_PERIOD.0,
        "slash" | "/" => VK_OEM_2.0,
        "backslash" | "\\" => VK_OEM_5.0,
        "semicolon" | ";" => VK_OEM_1.0,
        "quote" | "'" => VK_OEM_7.0,
        "bracketleft" | "[" => VK_OEM_4.0,
        "bracketright" | "]" => VK_OEM_6.0,
        _ => return None,
    };
    Some(u32::from(code))
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Computes the deterministic message-only window class name bound to `pipe_name`.
pub fn message_window_class_name(pipe_name: &str) -> String {
    studio_message_window_class(pipe_name)
}

fn find_studio_message_window(pipe_name: &str) -> Option<HWND> {
    let class_name = to_wide_null(&message_window_class_name(pipe_name));
    // `FindWindowW` skips message-only windows; `FindWindowExW` with `HWND_MESSAGE` locates them.
    // SAFETY: `class_name` is valid null-terminated UTF-16 living across the call.
    let existing = unsafe {
        FindWindowExW(
            HWND_MESSAGE,
            HWND::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
        )
    };
    let Ok(hwnd) = existing else {
        return None;
    };
    if hwnd.0.is_null() {
        None
    } else {
        Some(hwnd)
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Computes the deterministic per-pipe named mutex name used for cold-start single-instance locking.
pub fn single_instance_mutex_name(pipe_name: &str) -> String {
    format!("Local\\AppKilnStudio_{:016x}", fnv1a_64(pipe_name.as_bytes()))
}

/// Process-lifetime guard holding the per-pipe single-instance named mutex.
pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() && !self.handle.0.is_null() {
            // SAFETY: `self.handle` was returned by `CreateMutexW` and is closed once on drop.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// Attempts to acquire the per-pipe single-instance named mutex without blocking.
///
/// Returns `Ok(Some(guard))` for the primary instance, or `Ok(None)` when another instance
/// already holds the mutex.
pub fn try_acquire_single_instance(pipe_name: &str) -> Result<Option<SingleInstanceGuard>, String> {
    let mutex_name = to_wide_null(&single_instance_mutex_name(pipe_name));
    // SAFETY: `mutex_name` is null-terminated UTF-16 living across `CreateMutexW`.
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())) }
        .map_err(|e| format!("CreateMutexW failed: {e}"))?;
    let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already_exists {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Ok(None);
    }
    Ok(Some(SingleInstanceGuard { handle }))
}

/// Checks whether another Studio instance owns the message-only window for `pipe_name`.
///
/// Returns `true` when an existing instance was found (posting `WM_APP_SHOW_STUDIO`
/// unless `minimized_to_pill` is set).
pub fn notify_existing_instance(pipe_name: &str, minimized_to_pill: bool) -> bool {
    let Some(hwnd) = find_studio_message_window(pipe_name) else {
        return false;
    };
    if !minimized_to_pill {
        // SAFETY: `PostMessageW` is non-blocking and safe against an external HWND.
        let _ = unsafe { PostMessageW(hwnd, WM_APP_SHOW_STUDIO, WPARAM(0), LPARAM(0)) };
    }
    true
}

/// Posts `STUDIO_WM_QUIT` to the resident Studio instance owning `pipe_name`'s `HWND_MESSAGE` window.
#[cfg(test)]
pub fn notify_studio_quit(pipe_name: &str) -> bool {
    let Some(hwnd) = find_studio_message_window(pipe_name) else {
        return false;
    };
    // SAFETY: `PostMessageW` is non-blocking and safe against an external HWND.
    unsafe { PostMessageW(hwnd, STUDIO_WM_QUIT, WPARAM(0), LPARAM(0)).is_ok() }
}

/// Polls for the primary instance's message-only window up to `timeout` after losing the
/// cold-start single-instance mutex race (e.g., while instance #1 is starting `appkilnd`).
pub fn notify_existing_instance_with_retry(
    pipe_name: &str,
    minimized_to_pill: bool,
    timeout: Duration,
    poll_interval: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if notify_existing_instance(pipe_name, minimized_to_pill) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(poll_interval);
    }
}

/// Reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`.
///
/// Returns `true` when Windows app theme is dark (`0`), defaulting to `false` when unset.
pub fn is_system_dark() -> bool {
    let subkey = to_wide_null("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let value_name = to_wide_null("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: `subkey` and `value_name` are null-terminated UTF-16; `data`/`size` match `RRF_RT_REG_DWORD`.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_ok() && data == 0
}

fn backdrop_spec_for_pill_state(
    visual_state: PillVisualState,
) -> (BackdropKind, WindowCornerStyle) {
    match visual_state {
        PillVisualState::Expanded => (BackdropKind::Acrylic, WindowCornerStyle::Round),
        PillVisualState::Collapsed | PillVisualState::AutoHiddenEdge => {
            (BackdropKind::None, WindowCornerStyle::Default)
        }
    }
}

pub fn refresh_all_window_backdrops(app_handle: &AppHandle) {
    let dark = is_system_dark();
    if let Some(main_win) = app_handle.get_webview_window(crate::tray::MAIN_WINDOW_LABEL) {
        if let Ok(raw) = main_win.hwnd() {
            let _ = apply_window_backdrop(
                raw.0 as isize,
                BackdropKind::Mica,
                WindowCornerStyle::Round,
                dark,
            );
        }
    }
    if let Some(comp_win) = app_handle.get_webview_window(crate::companion::COMPANION_WINDOW_LABEL) {
        if let Ok(raw) = comp_win.hwnd() {
            let _ = apply_window_backdrop(
                raw.0 as isize,
                BackdropKind::Acrylic,
                WindowCornerStyle::Round,
                dark,
            );
        }
    }
    if let Some(pill_win) = app_handle.get_webview_window(PILL_WINDOW_LABEL) {
        if let Ok(raw) = pill_win.hwnd() {
            let pill_ctrl = app_handle.try_state::<Arc<PillWindowController>>();
            let visual_state = pill_ctrl
                .as_ref()
                .map(|c| c.inner().visual_state())
                .unwrap_or(PillVisualState::Collapsed);
            let (kind, corners) = backdrop_spec_for_pill_state(visual_state);
            let support = apply_window_backdrop(raw.0 as isize, kind, corners, dark);
            if let Some(ctrl) = pill_ctrl {
                ctrl.inner().record_applied_backdrop(kind, corners, dark, support);
            }
        }
    }
}

struct PillInner {
    sm: PillStateMachine,
    msg_hwnd: isize,
    msg_thread: Option<JoinHandle<()>>,
    shutting_down: bool,
    last_expand_at: Option<Instant>,
    blur_seq: u64,
    theme_refresh_seq: u64,
    window_gen: u64,
    dock_item_count: usize,
    intentional_destroy_hwnds: HashSet<isize>,
    last_applied_backdrop: Option<(BackdropKind, WindowCornerStyle, bool)>,
}

impl PillInner {
    fn bump_window_gen(&mut self) -> u64 {
        self.window_gen = self.window_gen.wrapping_add(1);
        self.window_gen
    }

    fn mark_intentional_destroy(&mut self, hwnd: isize) {
        if hwnd != 0 {
            self.intentional_destroy_hwnds.insert(hwnd);
        }
    }

    fn on_window_destroyed(&mut self, destroyed_hwnd: isize) -> Option<PillStateSnapshot> {
        if destroyed_hwnd != 0 && self.intentional_destroy_hwnds.remove(&destroyed_hwnd) {
            return None;
        }
        let changed = self.sm.visible || self.sm.expanded;
        self.sm.visible = false;
        self.sm.expanded = false;
        self.sm.hover_revealed = false;
        if changed {
            self.bump_window_gen();
            Some(self.sm.snapshot())
        } else {
            None
        }
    }
}

pub struct PillWindowController {
    inner: StdMutex<PillInner>,
}

impl PillWindowController {
    pub fn new() -> Self {
        let support = backdrop_support_for_build(detect_windows_build());
        Self {
            inner: StdMutex::new(PillInner {
                sm: PillStateMachine::new("Alt+Shift+K".to_string(), false, support),
                msg_hwnd: 0,
                msg_thread: None,
                shutting_down: false,
                last_expand_at: None,
                blur_seq: 0,
                theme_refresh_seq: 0,
                window_gen: 0,
                dock_item_count: 0,
                intentional_destroy_hwnds: HashSet::new(),
                last_applied_backdrop: None,
            }),
        }
    }

    pub fn visual_state(&self) -> PillVisualState {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .sm
            .visual_state()
    }

    fn record_applied_backdrop(
        &self,
        kind: BackdropKind,
        corners: WindowCornerStyle,
        dark: bool,
        support: WindowsBackdropSupport,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.last_applied_backdrop = Some((kind, corners, dark));
        inner.sm.set_backdrop_support(support);
    }

    pub fn snapshot(&self) -> PillStateSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .sm
            .snapshot()
    }

    pub fn desired_hotkey(&self) -> (bool, String) {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        (inner.sm.enabled, inner.sm.hotkey.clone())
    }

    pub fn is_enabled(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .sm
            .enabled
    }

    /// Starts the dedicated Win32 `HWND_MESSAGE` thread handling single-instance wakeups,
    /// global hotkey, wallpaper/theme change notifications, and fullscreen occlusion hooks.
    pub fn start_message_thread(self: &Arc<Self>, app_handle: AppHandle, pipe_name: String) {
        {
            let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if inner.shutting_down || inner.msg_thread.is_some() {
                return;
            }
        }

        let class_name = message_window_class_name(&pipe_name);
        let controller = Arc::clone(self);
        let (tx, rx) = mpsc::sync_channel::<isize>(1);

        let handle = std::thread::Builder::new()
            .name("appkiln-pill-win32".to_string())
            .spawn(move || {
                run_message_loop(app_handle, controller, class_name, tx);
            });

        let join_handle = match handle {
            Ok(h) => h,
            Err(err) => {
                eprintln!("appkiln-studio warning: failed to spawn Win32 message thread: {err}");
                return;
            }
        };

        // Store the join handle immediately so `shutdown()` can always join cleanly even if
        // the ready signal times out. The message thread itself writes `inner.msg_hwnd` under lock.
        let need_abort = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.msg_thread = Some(join_handle);
            inner.shutting_down
        };
        if need_abort {
            self.shutdown();
            return;
        }

        let _ = rx.recv_timeout(Duration::from_secs(3));
    }

    /// Synchronizes the pill controller, window geometry, hotkey registration, and
    /// fullscreen watcher against the latest daemon configuration.
    pub fn apply_settings(
        self: &Arc<Self>,
        app_handle: &AppHandle,
        kiln_root_configured: bool,
        settings: &Settings,
    ) -> PillStateSnapshot {
        let should_enable = kiln_root_configured && settings.pill_enabled;
        let (hotkey_changed, msg_hwnd, snapshot, gen, enabled_now) = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let prev_enabled = inner.sm.enabled;
            let hotkey_changed = inner.sm.set_hotkey(settings.pill_hotkey.clone())
                || prev_enabled != should_enable;
            inner.sm.set_auto_hide(settings.pill_auto_hide);
            inner.sm.set_enabled(should_enable);
            if should_enable && inner.sm.expanded {
                inner.last_expand_at = Some(Instant::now());
            }
            let gen = inner.bump_window_gen();
            (
                hotkey_changed,
                inner.msg_hwnd,
                inner.sm.snapshot(),
                gen,
                inner.sm.enabled,
            )
        };

        self.schedule_reconcile(app_handle, gen, snapshot.expanded);

        if msg_hwnd != 0 {
            post_msg_hwnd(msg_hwnd, WM_APP_UPDATE_WATCHERS);
            if hotkey_changed {
                post_msg_hwnd(msg_hwnd, WM_APP_UPDATE_HOTKEY);
            }
            if enabled_now {
                post_msg_hwnd(msg_hwnd, WM_APP_CHECK_FULLSCREEN);
            }
        }

        snapshot
    }

    pub fn set_expanded(self: &Arc<Self>, app_handle: &AppHandle, expanded: bool) -> PillStateSnapshot {
        self.apply_expand_op(app_handle, Some(expanded))
    }

    pub fn toggle_expanded(self: &Arc<Self>, app_handle: &AppHandle) -> PillStateSnapshot {
        self.apply_expand_op(app_handle, None)
    }

    fn apply_expand_op(
        self: &Arc<Self>,
        app_handle: &AppHandle,
        explicit: Option<bool>,
    ) -> PillStateSnapshot {
        let (changed, gen, snapshot, should_focus) = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let changed = match explicit {
                Some(expanded) => inner.sm.set_expanded(expanded),
                None => inner.sm.toggle_expanded(),
            };
            if changed && inner.sm.expanded {
                inner.last_expand_at = Some(Instant::now());
                inner.blur_seq = inner.blur_seq.wrapping_add(1);
            } else if !inner.sm.expanded {
                inner.blur_seq = inner.blur_seq.wrapping_add(1);
            }
            let gen = if changed {
                inner.bump_window_gen()
            } else {
                inner.window_gen
            };
            (changed, gen, inner.sm.snapshot(), inner.sm.expanded)
        };

        if changed {
            self.schedule_reconcile(app_handle, gen, should_focus);
        }
        snapshot
    }

    pub fn set_hover_reveal(
        self: &Arc<Self>,
        app_handle: &AppHandle,
        revealed: bool,
    ) -> PillStateSnapshot {
        let (changed, gen, snapshot) = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let changed = inner.sm.set_hover_revealed(revealed);
            let gen = if changed {
                inner.bump_window_gen()
            } else {
                inner.window_gen
            };
            (changed, gen, inner.sm.snapshot())
        };

        if changed {
            self.schedule_reconcile(app_handle, gen, false);
        }
        snapshot
    }

    pub fn set_dock_item_count(self: &Arc<Self>, app_handle: &AppHandle, count: usize) {
        let clamped = count.min(10);
        let maybe_gen = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if inner.dock_item_count == clamped {
                None
            } else {
                inner.dock_item_count = clamped;
                if inner.sm.enabled
                    && inner.sm.visible
                    && !inner.sm.expanded
                    && !inner.sm.edge_collapsed
                    && !inner.shutting_down
                {
                    Some(inner.bump_window_gen())
                } else {
                    None
                }
            }
        };
        if let Some(gen) = maybe_gen {
            self.schedule_reconcile(app_handle, gen, false);
        }
    }

    pub fn handle_focus_changed(self: &Arc<Self>, app_handle: &AppHandle, focused: bool) {
        if focused {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.blur_seq = inner.blur_seq.wrapping_add(1);
            return;
        }

        let seq = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if !inner.sm.expanded || inner.shutting_down {
                return;
            }
            inner.blur_seq = inner.blur_seq.wrapping_add(1);
            inner.blur_seq
        };

        let controller = Arc::clone(self);
        let handle = app_handle.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(BLUR_COLLAPSE_DEBOUNCE_MS)).await;
            let main_handle = handle.clone();
            let _ = handle.run_on_main_thread(move || {
                if main_handle
                    .get_webview_window(PILL_WINDOW_LABEL)
                    .is_some_and(|w| w.is_focused().unwrap_or(false))
                {
                    return;
                }
                let next_gen = {
                    let mut inner = controller.inner.lock().unwrap_or_else(|p| p.into_inner());
                    if inner.shutting_down || inner.blur_seq != seq || !inner.sm.expanded {
                        return;
                    }
                    let elapsed_ms = inner
                        .last_expand_at
                        .map_or(u128::MAX, |t| t.elapsed().as_millis());
                    if !inner.sm.should_collapse_on_blur(elapsed_ms) {
                        return;
                    }
                    if !inner.sm.set_expanded(false) {
                        return;
                    }
                    inner.blur_seq = inner.blur_seq.wrapping_add(1);
                    inner.bump_window_gen()
                };
                controller.reconcile_pill_window_on_main_thread(&main_handle, next_gen, false);
            });
        });
    }

    pub fn handle_window_destroyed(&self, app_handle: &AppHandle, destroyed_hwnd: isize) {
        let snapshot = self
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .on_window_destroyed(destroyed_hwnd);
        if let Some(snapshot) = snapshot {
            emit_pill_state(app_handle, &snapshot);
        }
    }

    fn apply_fullscreen_state(self: &Arc<Self>, app_handle: &AppHandle, occluded: bool) {
        let (changed, gen) = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if !inner.sm.enabled || inner.shutting_down {
                return;
            }
            let changed = inner.sm.set_fullscreen_hidden(occluded);
            let gen = if changed {
                inner.bump_window_gen()
            } else {
                inner.window_gen
            };
            (changed, gen)
        };
        if !changed {
            return;
        }
        self.schedule_reconcile(app_handle, gen, false);
    }

    /// Schedules pill window creation/reposition/hide/destroy strictly on the Tauri main thread.
    ///
    /// Because `run_on_main_thread` executes FIFO and every reconciliation verifies
    /// `inner.window_gen == expected_gen` before mutating or emitting, stale transitions
    /// (e.g., an expand racing fullscreen occlusion, or disable->enable destroy races)
    /// are safely dropped.
    fn schedule_reconcile(self: &Arc<Self>, app_handle: &AppHandle, expected_gen: u64, focus_if_expanded: bool) {
        let controller = Arc::clone(self);
        let handle = app_handle.clone();
        let _ = app_handle.run_on_main_thread(move || {
            controller.reconcile_pill_window_on_main_thread(&handle, expected_gen, focus_if_expanded);
        });
    }

    fn reconcile_pill_window_on_main_thread(
        &self,
        app_handle: &AppHandle,
        expected_gen: u64,
        focus_if_expanded: bool,
    ) {
        let (enabled, visible, visual_state, focus, snapshot) = {
            let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if inner.shutting_down || inner.window_gen != expected_gen {
                return;
            }
            let should_focus = focus_if_expanded
                && inner.sm.enabled
                && inner.sm.visible
                && inner.sm.expanded
                && !inner.sm.fullscreen_hidden;
            (
                inner.sm.enabled,
                inner.sm.visible,
                inner.sm.visual_state(),
                should_focus,
                inner.sm.snapshot(),
            )
        };

        if !enabled {
            self.destroy_pill_window_on_main_thread(app_handle, expected_gen);
        } else if !visible {
            hide_pill_window_on_main_thread(app_handle);
        } else {
            self.ensure_and_position_pill_on_main_thread(
                app_handle,
                expected_gen,
                visual_state,
                focus,
            );
        }

        let should_emit = {
            let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            !inner.shutting_down && inner.window_gen == expected_gen
        };
        if should_emit {
            emit_pill_state(app_handle, &snapshot);
        }
    }

    fn set_hotkey_registered(&self, app_handle: &AppHandle, registered: bool) {
        let (changed, snapshot) = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let changed = inner.sm.set_hotkey_registered(registered);
            (changed, inner.sm.snapshot())
        };
        if changed {
            emit_pill_state(app_handle, &snapshot);
        }
    }

    fn schedule_theme_refresh(self: &Arc<Self>, app_handle: &AppHandle) {
        let seq = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if inner.shutting_down {
                return;
            }
            inner.theme_refresh_seq = inner.theme_refresh_seq.wrapping_add(1);
            inner.theme_refresh_seq
        };

        let controller = Arc::clone(self);
        let handle = app_handle.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(THEME_REFRESH_DEBOUNCE_MS)).await;
            let current = {
                let inner = controller.inner.lock().unwrap_or_else(|p| p.into_inner());
                if inner.shutting_down {
                    return;
                }
                inner.theme_refresh_seq
            };
            if current != seq {
                return;
            }

            if let Some(state) = handle.try_state::<StudioState>() {
                match crate::commands::refresh_effective_theme_tokens(&state, true).await {
                    Ok(payload) => {
                        let _ = handle.emit(EVENT_THEME_UPDATED, payload);
                    }
                    Err(err) => {
                        eprintln!(
                            "appkiln-studio warning: failed to refresh wallpaper theme: {err}"
                        );
                    }
                }
            }

            let handle_for_backdrop = handle.clone();
            let _ = handle.run_on_main_thread(move || {
                refresh_all_window_backdrops(&handle_for_backdrop);
            });
        });
    }

    fn ensure_and_position_pill_on_main_thread(
        &self,
        app_handle: &AppHandle,
        expected_gen: u64,
        visual_state: PillVisualState,
        focus: bool,
    ) {
        let mut created_now = false;
        let window = match app_handle.get_webview_window(PILL_WINDOW_LABEL) {
            Some(existing) => existing,
            None => {
                let built = WebviewWindowBuilder::new(
                    app_handle,
                    PILL_WINDOW_LABEL,
                    WebviewUrl::App(PathBuf::from("pill")),
                )
                .title("AppKiln Pill")
                .transparent(true)
                .decorations(false)
                .shadow(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .resizable(false)
                .visible(false)
                .build();
                let win = match built {
                    Ok(w) => w,
                    Err(err) => {
                        eprintln!("appkiln-studio warning: failed to build pill window: {err}");
                        return;
                    }
                };
                created_now = true;
                if let Ok(raw_hwnd) = win.hwnd() {
                    let hwnd = HWND(raw_hwnd.0 as *mut c_void);
                    // Mark pill as tool window so it never clutters Alt+Tab and flush frame style once.
                    // SAFETY: `hwnd` belongs to this process's freshly created pill window.
                    unsafe {
                        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                        SetWindowLongPtrW(
                            hwnd,
                            GWL_EXSTYLE,
                            ex_style | (WS_EX_TOOLWINDOW.0 as isize),
                        );
                        let _ = SetWindowPos(
                            hwnd,
                            HWND::default(),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                        );
                    }
                }
                win
            }
        };

        // Re-check generation after `.build()` because WebView2 init pumps messages and a newer
        // state transition (e.g., fullscreen occlusion or disable) may have superseded this op.
        let win_hwnd = window.hwnd().map(|h| h.0 as isize).unwrap_or(0);
        let (still_current, must_destroy, last_backdrop, dock_item_count) = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let current = !inner.shutting_down
                && inner.window_gen == expected_gen
                && inner.sm.enabled
                && inner.sm.visible;
            let destroy_new = !current && (inner.shutting_down || !inner.sm.enabled);
            if destroy_new {
                inner.mark_intentional_destroy(win_hwnd);
            }
            (
                current,
                destroy_new,
                inner.last_applied_backdrop,
                inner.dock_item_count,
            )
        };
        if !still_current {
            if must_destroy && window.destroy().is_err() && win_hwnd != 0 {
                self.inner
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .intentional_destroy_hwnds
                    .remove(&win_hwnd);
            }
            return;
        }

        if win_hwnd != 0 {
            let dark = is_system_dark();
            let (kind, corners) = backdrop_spec_for_pill_state(visual_state);
            if created_now || last_backdrop != Some((kind, corners, dark)) {
                let support = apply_window_backdrop(win_hwnd, kind, corners, dark);
                self.record_applied_backdrop(kind, corners, dark, support);
            }
        }

        apply_pill_geometry(&window, app_handle, visual_state, dock_item_count, focus);
    }

    fn destroy_pill_window_on_main_thread(&self, app_handle: &AppHandle, expected_gen: u64) {
        let Some(window) = app_handle.get_webview_window(PILL_WINDOW_LABEL) else {
            return;
        };
        let win_hwnd = window.hwnd().map(|h| h.0 as isize).unwrap_or(0);
        let should_destroy = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if inner.window_gen != expected_gen || inner.sm.enabled {
                false
            } else {
                inner.mark_intentional_destroy(win_hwnd);
                true
            }
        };
        if !should_destroy {
            return;
        }
        hide_pill_window_on_main_thread(app_handle);
        if window.destroy().is_err() && win_hwnd != 0 {
            self.inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .intentional_destroy_hwnds
                .remove(&win_hwnd);
        } else {
            self.inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .last_applied_backdrop = None;
        }
    }

    /// Cleanly terminates the Win32 message thread, releasing `UnhookWinEvent`,
    /// `KillTimer`, `UnregisterHotKey`, and the message-only window class.
    pub fn shutdown(&self) {
        let (msg_hwnd, join_handle) = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.shutting_down = true;
            inner.blur_seq = inner.blur_seq.wrapping_add(1);
            inner.theme_refresh_seq = inner.theme_refresh_seq.wrapping_add(1);
            inner.bump_window_gen();
            let hwnd = inner.msg_hwnd;
            inner.msg_hwnd = 0;
            (hwnd, inner.msg_thread.take())
        };

        if msg_hwnd != 0 {
            post_msg_hwnd(msg_hwnd, WM_APP_SHUTDOWN);
        }
        if let Some(handle) = join_handle {
            let _ = handle.join();
        }
    }
}

fn post_msg_hwnd(raw_hwnd: isize, msg: u32) {
    if raw_hwnd == 0 {
        return;
    }
    let hwnd = HWND(raw_hwnd as *mut c_void);
    // SAFETY: `PostMessageW` never blocks and fails harmlessly if `hwnd` was destroyed.
    let _ = unsafe { PostMessageW(hwnd, msg, WPARAM(0), LPARAM(0)) };
}

fn hide_pill_window_on_main_thread(app_handle: &AppHandle) {
    if let Some(window) = app_handle.get_webview_window(PILL_WINDOW_LABEL) {
        if let Ok(raw_hwnd) = window.hwnd() {
            let hwnd = HWND(raw_hwnd.0 as *mut c_void);
            // SAFETY: `hwnd` belongs to this process's pill window.
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        } else {
            let _ = window.hide();
        }
    }
}

fn emit_pill_state(app_handle: &AppHandle, snapshot: &PillStateSnapshot) {
    let _ = app_handle.emit(EVENT_PILL_STATE, snapshot.clone());
}

fn work_area_and_dpi_for_pill(window: &WebviewWindow, app_handle: &AppHandle) -> (RectPx, u32) {
    if let Ok(raw_hwnd) = window.hwnd() {
        let hwnd_usize = raw_hwnd.0 as usize;
        if let Ok(area) = get_monitor_work_area(hwnd_usize) {
            if area.is_valid() {
                return (area, get_window_dpi(hwnd_usize));
            }
        }
    }
    if let Ok(Some(monitor)) = app_handle.primary_monitor() {
        let area = monitor.work_area();
        let left = area.position.x;
        let top = area.position.y;
        let right = left.saturating_add(area.size.width.min(i32::MAX as u32) as i32);
        let bottom = top.saturating_add(area.size.height.min(i32::MAX as u32) as i32);
        let rect = RectPx {
            left,
            top,
            right,
            bottom,
        };
        if rect.is_valid() {
            let dpi = (monitor.scale_factor() * 96.0).round().max(96.0) as u32;
            return (rect, dpi);
        }
    }
    (FALLBACK_WORK_AREA, 96)
}

fn apply_pill_geometry(
    window: &WebviewWindow,
    app_handle: &AppHandle,
    visual_state: PillVisualState,
    dock_item_count: usize,
    focus: bool,
) {
    let (work_area, dpi) = work_area_and_dpi_for_pill(window, app_handle);
    let rect = compute_pill_dock_rect(work_area, dpi, visual_state, dock_item_count);
    if let Ok(raw_hwnd) = window.hwnd() {
        let hwnd = HWND(raw_hwnd.0 as *mut c_void);
        let flags = SWP_NOACTIVATE;
        // SAFETY: `hwnd` belongs to this process's live pill window.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                flags,
            );
            if focus {
                let _ = window.show();
                let _ = window.set_focus();
            } else {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
        return;
    }
    if focus {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

struct MsgThreadContext {
    app_handle: AppHandle,
    controller: Arc<PillWindowController>,
    hwnd: HWND,
    hotkey_registered: bool,
    hook: HWINEVENTHOOK,
    timer_active: bool,
}

thread_local! {
    static MSG_CTX: RefCell<Option<MsgThreadContext>> = const { RefCell::new(None) };
}

fn run_message_loop(
    app_handle: AppHandle,
    controller: Arc<PillWindowController>,
    class_name: String,
    ready_tx: mpsc::SyncSender<isize>,
) {
    let class_w = to_wide_null(&class_name);
    // SAFETY: `GetModuleHandleW(None)` retrieves the current process HINSTANCE.
    let hinstance = unsafe { GetModuleHandleW(PCWSTR::null()).unwrap_or_default() };

    let wc = WNDCLASSW {
        lpfnWndProc: Some(msg_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: PCWSTR(class_w.as_ptr()),
        ..Default::default()
    };
    // SAFETY: `class_w` outlives `RegisterClassW` and `UnregisterClassW` below.
    let atom = unsafe { RegisterClassW(&wc) };
    if atom == 0 {
        let _ = ready_tx.send(0);
        return;
    }

    // SAFETY: Creates a message-only window (`HWND_MESSAGE`) owned by this dedicated thread.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_w.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            hinstance,
            None,
        )
    };
    let Ok(hwnd) = hwnd else {
        unsafe {
            let _ = UnregisterClassW(PCWSTR(class_w.as_ptr()), hinstance);
        }
        let _ = ready_tx.send(0);
        return;
    };

    let raw_hwnd = hwnd.0 as isize;
    let already_shutting_down = {
        let mut inner = controller.inner.lock().unwrap_or_else(|p| p.into_inner());
        if inner.shutting_down {
            true
        } else {
            inner.msg_hwnd = raw_hwnd;
            false
        }
    };
    if already_shutting_down {
        unsafe {
            let _ = DestroyWindow(hwnd);
            let _ = UnregisterClassW(PCWSTR(class_w.as_ptr()), hinstance);
        }
        let _ = ready_tx.send(0);
        return;
    }

    MSG_CTX.with(|cell| {
        *cell.borrow_mut() = Some(MsgThreadContext {
            app_handle,
            controller: Arc::clone(&controller),
            hwnd,
            hotkey_registered: false,
            hook: HWINEVENTHOOK::default(),
            timer_active: false,
        });
    });

    let _ = ready_tx.send(raw_hwnd);

    let mut msg = MSG::default();
    // SAFETY: Runs exclusively on this dedicated OS thread until `PostQuitMessage(0)` or error (`-1`).
    unsafe {
        while GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    {
        let mut inner = controller.inner.lock().unwrap_or_else(|p| p.into_inner());
        if inner.msg_hwnd == raw_hwnd {
            inner.msg_hwnd = 0;
        }
    }

    MSG_CTX.with(|cell| {
        if let Some(mut ctx) = cell.borrow_mut().take() {
            teardown_msg_resources(&mut ctx);
        }
    });

    unsafe {
        let _ = UnregisterClassW(PCWSTR(class_w.as_ptr()), hinstance);
    }
}

fn teardown_msg_resources(ctx: &mut MsgThreadContext) {
    if ctx.timer_active {
        // SAFETY: `ctx.hwnd` owns `FULLSCREEN_TIMER_ID` on this thread.
        let _ = unsafe { KillTimer(ctx.hwnd, FULLSCREEN_TIMER_ID) };
        ctx.timer_active = false;
    }
    if !ctx.hook.0.is_null() {
        // SAFETY: `ctx.hook` was returned by `SetWinEventHook` on this thread.
        let _ = unsafe { UnhookWinEvent(ctx.hook) };
        ctx.hook = HWINEVENTHOOK::default();
    }
    if ctx.hotkey_registered {
        // SAFETY: `ctx.hwnd` registered `PILL_HOTKEY_ID` on this thread.
        let _ = unsafe { UnregisterHotKey(ctx.hwnd, PILL_HOTKEY_ID) };
        ctx.hotkey_registered = false;
    }
}

fn try_register_hotkey_with<F>(enabled: bool, spec: &str, mut register_fn: F) -> bool
where
    F: FnMut(ParsedHotkey) -> Result<(), String>,
{
    if !enabled {
        return false;
    }
    let parsed = match parse_hotkey(spec) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("appkiln-studio warning: invalid pill hotkey: {err}");
            return false;
        }
    };
    match register_fn(parsed) {
        Ok(()) => true,
        Err(err) => {
            eprintln!("appkiln-studio warning: RegisterHotKey('{spec}') failed: {err}");
            false
        }
    }
}

fn update_hotkey_on_msg_thread() {
    let info = MSG_CTX.with(|cell| {
        let mut guard = cell.borrow_mut();
        let ctx = guard.as_mut()?;
        if ctx.hotkey_registered {
            let _ = unsafe { UnregisterHotKey(ctx.hwnd, PILL_HOTKEY_ID) };
            ctx.hotkey_registered = false;
        }
        let (enabled, spec) = ctx.controller.desired_hotkey();
        let hwnd = ctx.hwnd;
        let registered = try_register_hotkey_with(enabled, &spec, |parsed| {
            let mods = HOT_KEY_MODIFIERS(parsed.modifiers | MOD_NOREPEAT.0);
            unsafe { RegisterHotKey(hwnd, PILL_HOTKEY_ID, mods, parsed.vk) }
                .map_err(|err| err.to_string())
        });
        ctx.hotkey_registered = registered;
        Some((ctx.app_handle.clone(), Arc::clone(&ctx.controller), registered))
    });

    if let Some((app_handle, controller, registered)) = info {
        controller.set_hotkey_registered(&app_handle, registered);
    }
}

fn update_watchers_on_msg_thread() {
    MSG_CTX.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(ctx) = guard.as_mut() else {
            return;
        };
        let enabled = ctx.controller.is_enabled();
        if enabled {
            if !ctx.timer_active {
                let timer_id =
                    unsafe { SetTimer(ctx.hwnd, FULLSCREEN_TIMER_ID, FULLSCREEN_TIMER_MS, None) };
                ctx.timer_active = timer_id != 0;
            }
            if ctx.hook.0.is_null() {
                let hook = unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_FOREGROUND,
                        EVENT_SYSTEM_FOREGROUND,
                        None,
                        Some(win_event_proc),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                    )
                };
                ctx.hook = hook;
            }
        } else {
            if ctx.timer_active {
                let _ = unsafe { KillTimer(ctx.hwnd, FULLSCREEN_TIMER_ID) };
                ctx.timer_active = false;
            }
            if !ctx.hook.0.is_null() {
                let _ = unsafe { UnhookWinEvent(ctx.hook) };
                ctx.hook = HWINEVENTHOOK::default();
            }
        }
    });
}

fn check_fullscreen_on_msg_thread() {
    let info = MSG_CTX.with(|cell| {
        let guard = cell.borrow();
        let ctx = guard.as_ref()?;
        if !ctx.controller.is_enabled() {
            return None;
        }
        Some((ctx.app_handle.clone(), Arc::clone(&ctx.controller)))
    });
    let Some((app_handle, controller)) = info else {
        return;
    };
    let occluded = detect_fullscreen_occlusion(std::process::id());
    controller.apply_fullscreen_state(&app_handle, occluded);
}

fn matches_setting_change_name(text: &str) -> bool {
    text.eq_ignore_ascii_case("ImmersiveColorSet") || text.eq_ignore_ascii_case("Wallpaper")
}

fn is_immersive_color_set_change(wparam: WPARAM, lparam: LPARAM) -> bool {
    if wparam.0 == SPI_SETDESKWALLPAPER.0 as usize {
        return true;
    }
    if lparam.0 == 0 {
        return false;
    }
    // SAFETY: Windows passes a null-terminated UTF-16 string pointer in `lparam` for
    // `WM_SETTINGCHANGE`. We bound scanning to `MAX_SETTING_CHANGE_WCHARS` code units.
    let ptr = lparam.0 as *const u16;
    let mut len = 0usize;
    while len < MAX_SETTING_CHANGE_WCHARS {
        let ch = unsafe { *ptr.add(len) };
        if ch == 0 {
            break;
        }
        len += 1;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    let text = String::from_utf16_lossy(slice);
    matches_setting_change_name(&text)
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND {
        check_fullscreen_on_msg_thread();
    }
}

unsafe extern "system" fn msg_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // Check `explicit_quit` inside `main` wake callback before recreating.
        WM_APP_SHOW_STUDIO => {
            let app_opt = MSG_CTX.with(|cell| cell.borrow().as_ref().map(|c| c.app_handle.clone()));
            if let Some(app_handle) = app_opt {
                crate::tray::show_or_create_studio_window(&app_handle, None);
            }
            LRESULT(0)
        }
        WM_APP_UPDATE_HOTKEY => {
            update_hotkey_on_msg_thread();
            LRESULT(0)
        }
        WM_APP_UPDATE_WATCHERS => {
            update_watchers_on_msg_thread();
            LRESULT(0)
        }
        WM_APP_CHECK_FULLSCREEN => {
            check_fullscreen_on_msg_thread();
            LRESULT(0)
        }
        WM_HOTKEY => {
            if wparam.0 == PILL_HOTKEY_ID as usize {
                let info = MSG_CTX.with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .map(|c| (c.app_handle.clone(), Arc::clone(&c.controller)))
                });
                if let Some((app_handle, controller)) = info {
                    let handle = app_handle.clone();
                    let _ = app_handle.run_on_main_thread(move || {
                        let _ = controller.set_expanded(&handle, false);
                    });
                    crate::tray::show_or_create_studio_window(&app_handle, None);
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == FULLSCREEN_TIMER_ID {
                check_fullscreen_on_msg_thread();
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if is_immersive_color_set_change(wparam, lparam) {
                let info = MSG_CTX.with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .map(|c| (c.app_handle.clone(), Arc::clone(&c.controller)))
                });
                if let Some((app_handle, controller)) = info {
                    controller.schedule_theme_refresh(&app_handle);
                }
            }
            LRESULT(0)
        }
        WM_DWMCOLORIZATIONCOLORCHANGED => {
            let info = MSG_CTX.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map(|c| (c.app_handle.clone(), Arc::clone(&c.controller)))
            });
            if let Some((app_handle, controller)) = info {
                controller.schedule_theme_refresh(&app_handle);
            }
            LRESULT(0)
        }
        WM_APP_SHUTDOWN | WM_CLOSE => {
            MSG_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    teardown_msg_resources(ctx);
                }
            });
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        STUDIO_WM_QUIT => {
            let app_opt = MSG_CTX.with(|cell| cell.borrow().as_ref().map(|c| c.app_handle.clone()));
            if let Some(app_handle) = app_opt {
                if let Some(state) = app_handle.try_state::<StudioState>() {
                    state.set_explicit_quit(true);
                }
                app_handle.exit(0);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            MSG_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    teardown_msg_resources(ctx);
                }
            });
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hotkey_accepts_valid_combos_and_rejects_unmodified_or_invalid() {
        let alt_shift_k = parse_hotkey("Alt+Shift+K").expect("Alt+Shift+K should parse");
        assert_eq!(alt_shift_k.modifiers, MOD_ALT.0 | MOD_SHIFT.0);
        assert_eq!(alt_shift_k.vk, u32::from(b'K'));

        let ctrl_alt_p = parse_hotkey(" ctrl + alt + p ").expect("ctrl+alt+p should parse");
        assert_eq!(ctrl_alt_p.modifiers, MOD_CONTROL.0 | MOD_ALT.0);
        assert_eq!(ctrl_alt_p.vk, u32::from(b'P'));

        let win_space = parse_hotkey("Win+Space").expect("Win+Space should parse");
        assert_eq!(win_space.modifiers, MOD_WIN.0);
        assert_eq!(win_space.vk, u32::from(VK_SPACE.0));

        let f12 = parse_hotkey("Ctrl+F12").expect("Ctrl+F12 should parse");
        assert_eq!(f12.modifiers, MOD_CONTROL.0);
        assert_eq!(f12.vk, 0x7B);

        let digit = parse_hotkey("Alt+1").expect("Alt+1 should parse");
        assert_eq!(digit.modifiers, MOD_ALT.0);
        assert_eq!(digit.vk, u32::from(b'1'));

        for bad in [
            "",
            "   ",
            "K",
            "F5",
            "Alt+Shift",
            "Alt+Alt+K",
            "Ctrl+Control+K",
            "Alt++K",
            "Alt+Shift+",
            "+Alt+K",
            "Alt+K+J",
            "Alt+UnknownKey",
            "Super+K",
            "Alt+F25",
            "Alt+F0",
        ] {
            assert!(
                parse_hotkey(bad).is_err(),
                "expected invalid hotkey '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn pill_state_transitions_handle_expand_autohide_and_fullscreen() {
        let mut sm = PillStateMachine::new(
            "Alt+Shift+K".to_string(),
            false,
            WindowsBackdropSupport::Win11Backdrop,
        );
        assert!(!sm.snapshot().visible);
        assert!(!sm.set_expanded(true));

        sm.set_enabled(true);
        assert!(sm.snapshot().visible);
        assert!(!sm.snapshot().expanded);
        assert!(!sm.snapshot().edge_collapsed);
        assert_eq!(sm.visual_state(), PillVisualState::Collapsed);

        assert!(sm.toggle_expanded());
        assert!(sm.snapshot().expanded);
        assert_eq!(sm.visual_state(), PillVisualState::Expanded);

        // Blur debounce protects against immediate collapse after hotkey expand.
        assert!(!sm.should_collapse_on_blur(0));
        assert!(!sm.should_collapse_on_blur(u128::from(BLUR_COLLAPSE_DEBOUNCE_MS) - 1));
        assert!(sm.should_collapse_on_blur(u128::from(BLUR_COLLAPSE_DEBOUNCE_MS)));

        sm.set_auto_hide(true);
        assert!(sm.snapshot().expanded);
        assert!(!sm.snapshot().edge_collapsed);

        // Collapsing while auto_hide is active transitions to top edge bar.
        assert!(sm.set_expanded(false));
        assert!(!sm.snapshot().expanded);
        assert!(sm.snapshot().edge_collapsed);
        assert_eq!(sm.visual_state(), PillVisualState::AutoHiddenEdge);

        // Hover reveals the full collapsed pill without stealing focus/expanding.
        sm.set_hover_revealed(true);
        assert!(!sm.snapshot().edge_collapsed);
        assert_eq!(sm.visual_state(), PillVisualState::Collapsed);

        sm.set_hover_revealed(false);
        assert!(sm.snapshot().edge_collapsed);
        assert_eq!(sm.visual_state(), PillVisualState::AutoHiddenEdge);

        // Fullscreen hides immediately and ignores expand requests until fullscreen ends.
        sm.set_expanded(true);
        assert!(sm.snapshot().expanded);
        sm.set_fullscreen_hidden(true);
        assert!(sm.snapshot().fullscreen_hidden);
        assert!(!sm.snapshot().visible);
        assert!(!sm.snapshot().expanded);
        assert!(!sm.set_expanded(true));

        // Exiting fullscreen restores visibility and auto-hide edge state.
        sm.set_fullscreen_hidden(false);
        assert!(!sm.snapshot().fullscreen_hidden);
        assert!(sm.snapshot().visible);
        assert!(sm.snapshot().edge_collapsed);
        assert_eq!(sm.visual_state(), PillVisualState::AutoHiddenEdge);

        // Disabling resets visible/expanded/edge_collapsed.
        sm.set_enabled(false);
        let off = sm.snapshot();
        assert!(!off.visible);
        assert!(!off.expanded);
        assert!(!off.edge_collapsed);
    }

    #[test]
    fn message_window_class_name_is_deterministic_and_scoped_by_pipe() {
        let a1 = message_window_class_name(r"\\.\pipe\appkiln-alpha");
        let a2 = message_window_class_name(r"\\.\pipe\appkiln-alpha");
        let b = message_window_class_name(r"\\.\pipe\appkiln-beta");
        assert_eq!(a1, a2);
        assert_ne!(a1, b);
        assert!(a1.starts_with("AppKilnStudioMsg_"));
    }

    #[test]
    fn hotkey_registration_degrades_gracefully_on_invalid_or_conflict() {
        let mut calls = 0usize;
        assert!(!try_register_hotkey_with(false, "Alt+Shift+K", |_| {
            calls += 1;
            Ok(())
        }));
        assert_eq!(calls, 0);

        assert!(!try_register_hotkey_with(true, "K", |_| {
            calls += 1;
            Ok(())
        }));
        assert_eq!(calls, 0);

        let mut sm = PillStateMachine::new(
            "Alt+Shift+K".to_string(),
            false,
            WindowsBackdropSupport::Win11Backdrop,
        );
        sm.set_enabled(true);
        let conflict_registered = try_register_hotkey_with(true, "Alt+Shift+K", |_| {
            calls += 1;
            Err("hotkey already registered".to_string())
        });
        assert_eq!(calls, 1);
        assert!(!conflict_registered);
        sm.set_hotkey_registered(conflict_registered);
        assert!(sm.snapshot().visible);
        assert!(!sm.snapshot().hotkey_registered);

        let ok_registered = try_register_hotkey_with(true, "Alt+Shift+K", |parsed| {
            calls += 1;
            assert_eq!(parsed.modifiers, MOD_ALT.0 | MOD_SHIFT.0);
            assert_eq!(parsed.vk, u32::from(b'K'));
            Ok(())
        });
        assert_eq!(calls, 2);
        assert!(ok_registered);
        sm.set_hotkey_registered(ok_registered);
        assert!(sm.snapshot().hotkey_registered);
    }

    struct TempMsgWindow {
        hwnd: HWND,
        class_w: Vec<u16>,
        hinstance: windows::Win32::Foundation::HMODULE,
    }

    unsafe extern "system" fn test_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    impl TempMsgWindow {
        fn new(pipe_name: &str) -> Self {
            let class_w = to_wide_null(&message_window_class_name(pipe_name));
            let hinstance = unsafe { GetModuleHandleW(PCWSTR::null()).unwrap_or_default() };
            let wc = WNDCLASSW {
                lpfnWndProc: Some(test_wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: PCWSTR(class_w.as_ptr()),
                ..Default::default()
            };
            let atom = unsafe { RegisterClassW(&wc) };
            assert_ne!(atom, 0, "RegisterClassW failed for test message window");
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(class_w.as_ptr()),
                    PCWSTR::null(),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    None,
                    hinstance,
                    None,
                )
            }
            .expect("CreateWindowExW failed for test message window");
            Self {
                hwnd,
                class_w,
                hinstance,
            }
        }
    }

    impl Drop for TempMsgWindow {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
                let _ = UnregisterClassW(PCWSTR(self.class_w.as_ptr()), self.hinstance);
            }
        }
    }

    #[test]
    fn notify_existing_instance_delivers_wakeup_only_when_not_silent() {
        use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, PM_REMOVE};

        let pipe = format!(
            r"\\.\pipe\appkiln-test-notify-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        );
        let win = TempMsgWindow::new(&pipe);

        assert!(notify_existing_instance(&pipe, true));
        let mut msg = MSG::default();
        let has_silent_msg = unsafe {
            PeekMessageW(&mut msg, win.hwnd, WM_APP_SHOW_STUDIO, WM_APP_SHOW_STUDIO, PM_REMOVE)
                .as_bool()
        };
        assert!(
            !has_silent_msg,
            "silent --minimized-to-pill wakeup must not post WM_APP_SHOW_STUDIO"
        );

        assert!(notify_existing_instance(&pipe, false));
        let mut wake_msg = MSG::default();
        let has_wake_msg = unsafe {
            PeekMessageW(
                &mut wake_msg,
                win.hwnd,
                WM_APP_SHOW_STUDIO,
                WM_APP_SHOW_STUDIO,
                PM_REMOVE,
            )
            .as_bool()
        };
        assert!(
            has_wake_msg,
            "non-silent duplicate launch must post WM_APP_SHOW_STUDIO"
        );
        assert_eq!(wake_msg.message, WM_APP_SHOW_STUDIO);
    }

    #[test]
    fn notify_studio_quit_delivers_quit_message_to_message_window() {
        use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, PM_REMOVE};

        let pipe = format!(
            r"\\.\pipe\appkiln-test-quit-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        );
        let win = TempMsgWindow::new(&pipe);

        assert!(notify_studio_quit(&pipe));
        let mut quit_msg = MSG::default();
        let has_quit_msg = unsafe {
            PeekMessageW(&mut quit_msg, win.hwnd, STUDIO_WM_QUIT, STUDIO_WM_QUIT, PM_REMOVE)
                .as_bool()
        };
        assert!(has_quit_msg, "notify_studio_quit must post STUDIO_WM_QUIT");
        assert_eq!(quit_msg.message, STUDIO_WM_QUIT);

        assert!(!notify_studio_quit(&format!("{pipe}-missing")));
    }

    #[test]
    fn backdrop_spec_avoids_acrylic_corners_when_collapsed_or_auto_hidden() {
        assert_eq!(
            backdrop_spec_for_pill_state(PillVisualState::Collapsed),
            (BackdropKind::None, WindowCornerStyle::Default)
        );
        assert_eq!(
            backdrop_spec_for_pill_state(PillVisualState::AutoHiddenEdge),
            (BackdropKind::None, WindowCornerStyle::Default)
        );
        assert_eq!(
            backdrop_spec_for_pill_state(PillVisualState::Expanded),
            (BackdropKind::Acrylic, WindowCornerStyle::Round)
        );
    }

    #[test]
    fn setting_change_matches_immersive_color_set_and_wallpaper() {
        assert!(matches_setting_change_name("ImmersiveColorSet"));
        assert!(matches_setting_change_name("immersivecolorset"));
        assert!(matches_setting_change_name("Wallpaper"));
        assert!(matches_setting_change_name("wallpaper"));
        assert!(!matches_setting_change_name("Environment"));
        assert!(!matches_setting_change_name(""));
    }

    #[test]
    fn single_instance_mutex_blocks_second_holder_on_same_pipe() {
        let pipe = format!(
            r"\\.\pipe\appkiln-test-mutex-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        );
        let other_pipe = format!("{pipe}-other");

        let guard1 = try_acquire_single_instance(&pipe)
            .expect("first mutex acquire should succeed")
            .expect("first holder should own single-instance mutex");
        let guard2 = try_acquire_single_instance(&pipe)
            .expect("second mutex check should not error");
        assert!(guard2.is_none(), "second holder on same pipe must be rejected");

        let other_guard = try_acquire_single_instance(&other_pipe)
            .expect("other pipe acquire should succeed");
        assert!(other_guard.is_some(), "distinct pipe must acquire independently");

        drop(guard1);
        let guard3 = try_acquire_single_instance(&pipe)
            .expect("re-acquire after drop should succeed");
        assert!(guard3.is_some(), "mutex must be acquirable after guard drops");
    }

    #[test]
    fn intentional_destroy_does_not_clobber_concurrent_reenable() {
        let controller = PillWindowController::new();
        let old_hwnd: isize = 0x1234;
        let unexpected_hwnd: isize = 0x5678;

        // 1. Initial enable -> disable transition.
        let disable_gen = {
            let mut inner = controller.inner.lock().unwrap();
            inner.sm.set_enabled(true);
            inner.bump_window_gen();
            inner.sm.set_enabled(false);
            inner.bump_window_gen()
        };

        // 2. Main thread validates disable_gen and marks old_hwnd as intentional destroy.
        {
            let mut inner = controller.inner.lock().unwrap();
            assert_eq!(inner.window_gen, disable_gen);
            assert!(!inner.sm.enabled);
            inner.mark_intentional_destroy(old_hwnd);
        }

        // 3. Before WindowEvent::Destroyed arrives, a worker thread re-enables the pill.
        let enable_gen = {
            let mut inner = controller.inner.lock().unwrap();
            inner.sm.set_enabled(true);
            inner.bump_window_gen()
        };

        // 4. Delayed Destroyed event for old_hwnd must be ignored without changing state or gen.
        let ignored = controller
            .inner
            .lock()
            .unwrap()
            .on_window_destroyed(old_hwnd);
        assert!(ignored.is_none());
        {
            let inner = controller.inner.lock().unwrap();
            assert_eq!(inner.window_gen, enable_gen);
            assert!(inner.sm.enabled);
            assert!(inner.sm.visible);
            assert!(inner.intentional_destroy_hwnds.is_empty());
        }

        // 5. An unexpected Destroyed event for a different HWND still clears visibility and bumps gen.
        let unexpected = controller
            .inner
            .lock()
            .unwrap()
            .on_window_destroyed(unexpected_hwnd)
            .expect("unexpected destroy should produce state snapshot");
        assert!(!unexpected.visible);
        assert!(!unexpected.expanded);
        assert_eq!(controller.inner.lock().unwrap().window_gen, enable_gen + 1);
    }
}
