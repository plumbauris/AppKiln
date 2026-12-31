use crate::commands::StudioState;
use kiln_core::Settings;
use kiln_window::{
    apply_window_backdrop, backdrop_support_for_build, compute_pill_rect,
    detect_fullscreen_occlusion, detect_windows_build, get_monitor_work_area, get_window_dpi,
    BackdropKind, PillVisualState, RectPx, WindowCornerStyle, WindowsBackdropSupport,
};
use serde::Serialize;
use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex as StdMutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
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
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SW_HIDE,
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
const WM_APP_SHOW_STUDIO: u32 = WM_APP + 1;
const WM_APP_UPDATE_HOTKEY: u32 = WM_APP + 2;
const WM_APP_UPDATE_WATCHERS: u32 = WM_APP + 3;
const WM_APP_CHECK_FULLSCREEN: u32 = WM_APP + 4;
const WM_APP_SHUTDOWN: u32 = WM_APP + 5;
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
    format!("AppKilnStudioMsg_{:016x}", fnv1a_64(pipe_name.as_bytes()))
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Checks whether another Studio instance owns the message-only window for `pipe_name`.
///
/// Returns `true` when an existing instance was found (posting `WM_APP_SHOW_STUDIO`
/// unless `minimized_to_pill` is set).
pub fn notify_existing_instance(pipe_name: &str, minimized_to_pill: bool) -> bool {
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
        return false;
    };
    if hwnd.0.is_null() {
        return false;
    }
    if !minimized_to_pill {
        // SAFETY: `PostMessageW` is non-blocking and safe against an external HWND.
        let _ = unsafe { PostMessageW(hwnd, WM_APP_SHOW_STUDIO, WPARAM(0), LPARAM(0)) };
    }
    true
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
            let _ = apply_window_backdrop(
                raw.0 as isize,
                BackdropKind::Acrylic,
                WindowCornerStyle::Round,
                dark,
            );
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
            }),
        }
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

        let created_hwnd = rx.recv_timeout(Duration::from_secs(3)).unwrap_or(0);
        {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.msg_hwnd = created_hwnd;
            inner.msg_thread = Some(join_handle);
        }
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
        let (hotkey_changed, msg_hwnd, snapshot, visual_state, enabled_now) = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let prev_enabled = inner.sm.enabled;
            let hotkey_changed = inner.sm.set_hotkey(settings.pill_hotkey.clone())
                || prev_enabled != should_enable;
            inner.sm.set_auto_hide(settings.pill_auto_hide);
            inner.sm.set_enabled(should_enable);
            if should_enable && inner.sm.expanded {
                inner.last_expand_at = Some(Instant::now());
            }
            (
                hotkey_changed,
                inner.msg_hwnd,
                inner.sm.snapshot(),
                inner.sm.visual_state(),
                inner.sm.enabled,
            )
        };

        if enabled_now {
            self.ensure_pill_window(app_handle, visual_state, snapshot.visible, snapshot.expanded);
        } else {
            destroy_pill_window(app_handle);
        }

        if msg_hwnd != 0 {
            post_msg_hwnd(msg_hwnd, WM_APP_UPDATE_WATCHERS);
            if hotkey_changed {
                post_msg_hwnd(msg_hwnd, WM_APP_UPDATE_HOTKEY);
            }
            if enabled_now {
                post_msg_hwnd(msg_hwnd, WM_APP_CHECK_FULLSCREEN);
            }
        }

        emit_pill_state(app_handle, &snapshot);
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
        let (changed, snapshot, visual_state, should_position) = {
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
            (
                changed,
                inner.sm.snapshot(),
                inner.sm.visual_state(),
                inner.sm.enabled && !inner.sm.fullscreen_hidden,
            )
        };

        if changed && should_position {
            self.ensure_pill_window(app_handle, visual_state, snapshot.visible, snapshot.expanded);
            emit_pill_state(app_handle, &snapshot);
        } else if changed {
            emit_pill_state(app_handle, &snapshot);
        }
        snapshot
    }

    pub fn set_hover_reveal(
        self: &Arc<Self>,
        app_handle: &AppHandle,
        revealed: bool,
    ) -> PillStateSnapshot {
        let (changed, snapshot, visual_state, should_position) = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let changed = inner.sm.set_hover_revealed(revealed);
            (
                changed,
                inner.sm.snapshot(),
                inner.sm.visual_state(),
                inner.sm.enabled && !inner.sm.fullscreen_hidden && !inner.sm.expanded,
            )
        };

        if changed && should_position {
            self.ensure_pill_window(app_handle, visual_state, snapshot.visible, false);
            emit_pill_state(app_handle, &snapshot);
        }
        snapshot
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
            let should_collapse = {
                let inner = controller.inner.lock().unwrap_or_else(|p| p.into_inner());
                if inner.shutting_down || inner.blur_seq != seq || !inner.sm.expanded {
                    false
                } else {
                    let elapsed_ms = inner
                        .last_expand_at
                        .map_or(u128::MAX, |t| t.elapsed().as_millis());
                    inner.sm.should_collapse_on_blur(elapsed_ms)
                }
            };
            if !should_collapse {
                return;
            }
            if handle
                .get_webview_window(PILL_WINDOW_LABEL)
                .is_some_and(|w| w.is_focused().unwrap_or(false))
            {
                return;
            }
            controller.set_expanded(&handle, false);
        });
    }

    pub fn handle_window_destroyed(&self, app_handle: &AppHandle) {
        let (changed, snapshot) = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let changed = inner.sm.visible || inner.sm.expanded;
            inner.sm.visible = false;
            inner.sm.expanded = false;
            inner.sm.hover_revealed = false;
            (changed, inner.sm.snapshot())
        };
        if changed {
            emit_pill_state(app_handle, &snapshot);
        }
    }

    fn apply_fullscreen_state(self: &Arc<Self>, app_handle: &AppHandle, occluded: bool) {
        let (changed, snapshot, visual_state, enabled) = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if !inner.sm.enabled || inner.shutting_down {
                return;
            }
            let changed = inner.sm.set_fullscreen_hidden(occluded);
            (
                changed,
                inner.sm.snapshot(),
                inner.sm.visual_state(),
                inner.sm.enabled,
            )
        };
        if !changed || !enabled {
            return;
        }

        let handle = app_handle.clone();
        let controller = Arc::clone(self);
        let _ = app_handle.run_on_main_thread(move || {
            if occluded {
                hide_pill_window_only(&handle);
            } else {
                controller.ensure_pill_window(&handle, visual_state, snapshot.visible, false);
            }
            emit_pill_state(&handle, &snapshot);
        });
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

    fn ensure_pill_window(
        &self,
        app_handle: &AppHandle,
        visual_state: PillVisualState,
        visible: bool,
        focus: bool,
    ) {
        if !visible {
            hide_pill_window_only(app_handle);
            return;
        }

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
                if let Ok(raw_hwnd) = win.hwnd() {
                    let hwnd = HWND(raw_hwnd.0 as *mut c_void);
                    // Mark pill as tool window so it never clutters Alt+Tab.
                    // SAFETY: `hwnd` belongs to this process's freshly created pill window.
                    unsafe {
                        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                        SetWindowLongPtrW(
                            hwnd,
                            GWL_EXSTYLE,
                            ex_style | (WS_EX_TOOLWINDOW.0 as isize),
                        );
                    }
                    let support = apply_window_backdrop(
                        raw_hwnd.0 as isize,
                        BackdropKind::Acrylic,
                        WindowCornerStyle::Round,
                        is_system_dark(),
                    );
                    self.inner
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .sm
                        .set_backdrop_support(support);
                }
                win
            }
        };

        apply_pill_geometry(&window, app_handle, visual_state, focus);
    }

    /// Cleanly terminates the Win32 message thread, releasing `UnhookWinEvent`,
    /// `KillTimer`, `UnregisterHotKey`, and the message-only window class.
    pub fn shutdown(&self) {
        let (msg_hwnd, join_handle) = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.shutting_down = true;
            inner.blur_seq = inner.blur_seq.wrapping_add(1);
            inner.theme_refresh_seq = inner.theme_refresh_seq.wrapping_add(1);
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

fn hide_pill_window_only(app_handle: &AppHandle) {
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

fn destroy_pill_window(app_handle: &AppHandle) {
    if let Some(window) = app_handle.get_webview_window(PILL_WINDOW_LABEL) {
        hide_pill_window_only(app_handle);
        let _ = app_handle.run_on_main_thread(move || {
            let _ = window.destroy();
        });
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
    focus: bool,
) {
    let (work_area, dpi) = work_area_and_dpi_for_pill(window, app_handle);
    let rect = compute_pill_rect(work_area, dpi, visual_state);
    if let Ok(raw_hwnd) = window.hwnd() {
        let hwnd = HWND(raw_hwnd.0 as *mut c_void);
        let flags = SWP_FRAMECHANGED | SWP_NOACTIVATE;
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

    MSG_CTX.with(|cell| {
        *cell.borrow_mut() = Some(MsgThreadContext {
            app_handle,
            controller,
            hwnd,
            hotkey_registered: false,
            hook: HWINEVENTHOOK::default(),
            timer_active: false,
        });
    });

    let _ = ready_tx.send(hwnd.0 as isize);

    let mut msg = MSG::default();
    // SAFETY: Runs exclusively on this dedicated OS thread until `PostQuitMessage(0)`.
    unsafe {
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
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

fn update_hotkey_on_msg_thread() {
    let info = MSG_CTX.with(|cell| {
        let mut guard = cell.borrow_mut();
        let ctx = guard.as_mut()?;
        if ctx.hotkey_registered {
            let _ = unsafe { UnregisterHotKey(ctx.hwnd, PILL_HOTKEY_ID) };
            ctx.hotkey_registered = false;
        }
        let (enabled, spec) = ctx.controller.desired_hotkey();
        let registered = if enabled {
            match parse_hotkey(&spec) {
                Ok(parsed) => {
                    let mods = HOT_KEY_MODIFIERS(parsed.modifiers | MOD_NOREPEAT.0);
                    match unsafe { RegisterHotKey(ctx.hwnd, PILL_HOTKEY_ID, mods, parsed.vk) } {
                        Ok(()) => true,
                        Err(err) => {
                            eprintln!(
                                "appkiln-studio warning: RegisterHotKey('{spec}') failed: {err}"
                            );
                            false
                        }
                    }
                }
                Err(err) => {
                    eprintln!("appkiln-studio warning: invalid pill hotkey: {err}");
                    false
                }
            }
        } else {
            false
        };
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
    text.eq_ignore_ascii_case("ImmersiveColorSet")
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
                tauri::async_runtime::spawn(async move {
                    crate::tray::show_or_create_studio_window(&app_handle, None);
                });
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
                        controller.toggle_expanded(&handle);
                    });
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
}
