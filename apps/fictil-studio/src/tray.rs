use crate::commands::{rpc_call, MainWindowBounds, StudioState};
use crate::pill::{is_system_dark, PillWindowController};
use fictil_core::{Settings, UiLanguage};
use fictil_window::{apply_window_backdrop, BackdropKind, WindowCornerStyle};
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Position, Size, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder, Wry,
};
use windows::Win32::Globalization::GetUserDefaultUILanguage;

pub const MAIN_WINDOW_LABEL: &str = "main";
pub const TRAY_ICON_ID: &str = "fictil-tray";
pub const EVENT_STUDIO_ACTION: &str = "fictil://studio-action";
pub const EVENT_SETTINGS_UPDATED: &str = "fictil://settings-updated";

const MENU_TOGGLE_PILL_ID: &str = "toggle_pill";
const MENU_OPEN_STUDIO_ID: &str = "open_studio";
const MENU_QUIT_APP_ID: &str = "quit_app";
const TRAY_ICON_PNG: &[u8] = include_bytes!("../icons/32x32.png");
const LANG_CHINESE_PRIMARY: u16 = 0x0004;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    ExitProcess,
    DestroyMainAndKeepResident,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClosePolicyInputs {
    pub explicit_quit: bool,
    pub fictil_root_configured: bool,
    pub pill_enabled: bool,
    pub tray_keep_alive: bool,
}

pub fn evaluate_close_policy(inputs: ClosePolicyInputs) -> CloseDecision {
    if inputs.explicit_quit || !inputs.fictil_root_configured {
        return CloseDecision::ExitProcess;
    }
    // Once initialized, closing the main home window always minimizes to the system tray
    // (releasing WebView2 memory while staying resident); explicit tray "Quit Fictil" exits.
    let _ = (inputs.pill_enabled, inputs.tray_keep_alive);
    CloseDecision::DestroyMainAndKeepResident
}

pub fn should_keep_resident(inputs: ClosePolicyInputs) -> bool {
    evaluate_close_policy(inputs) == CloseDecision::DestroyMainAndKeepResident
}

pub fn should_show_main_on_startup(
    minimized_to_pill: bool,
    fictil_root_configured: bool,
    pill_enabled: bool,
    tray_keep_alive: bool,
) -> bool {
    if !minimized_to_pill || !fictil_root_configured {
        return true;
    }
    !(pill_enabled || tray_keep_alive)
}

pub fn parse_minimized_to_pill_arg(args: impl IntoIterator<Item = String>) -> bool {
    args.into_iter().any(|arg| arg == "--minimized-to-pill")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrayLabels {
    toggle_pill: &'static str,
    open_studio: &'static str,
    quit_app: &'static str,
}

fn is_chinese_ui(lang: UiLanguage) -> bool {
    match lang {
        UiLanguage::ZhCn => true,
        UiLanguage::En => false,
        UiLanguage::Auto => {
            // SAFETY: `GetUserDefaultUILanguage` takes no pointers and cannot fail.
            let id = unsafe { GetUserDefaultUILanguage() };
            (id & 0x03FF) == LANG_CHINESE_PRIMARY
        }
    }
}

fn labels_for_language(is_zh: bool, pill_enabled: bool) -> TrayLabels {
    if is_zh {
        TrayLabels {
            toggle_pill: if pill_enabled {
                "显示/收起灵动胶囊"
            } else {
                "启用灵动胶囊"
            },
            open_studio: "打开 Fictil 工作台",
            quit_app: "退出 Fictil",
        }
    } else {
        TrayLabels {
            toggle_pill: if pill_enabled {
                "Toggle Fictil Pill"
            } else {
                "Enable Fictil Pill"
            },
            open_studio: "Open Fictil Studio",
            quit_app: "Quit Fictil",
        }
    }
}

pub struct TrayController {
    toggle_pill: StdMutex<Option<MenuItem<Wry>>>,
    open_studio: StdMutex<Option<MenuItem<Wry>>>,
    quit_app: StdMutex<Option<MenuItem<Wry>>>,
}

impl TrayController {
    pub fn new() -> Self {
        Self {
            toggle_pill: StdMutex::new(None),
            open_studio: StdMutex::new(None),
            quit_app: StdMutex::new(None),
        }
    }

    pub fn install(&self, app_handle: &AppHandle, lang: UiLanguage, pill_enabled: bool) {
        let labels = labels_for_language(is_chinese_ui(lang), pill_enabled);
        let Ok(toggle_item) =
            MenuItem::with_id(app_handle, MENU_TOGGLE_PILL_ID, labels.toggle_pill, true, None::<&str>)
        else {
            eprintln!("fictil-studio warning: failed to create toggle_pill tray menu item");
            return;
        };
        let Ok(open_item) =
            MenuItem::with_id(app_handle, MENU_OPEN_STUDIO_ID, labels.open_studio, true, None::<&str>)
        else {
            eprintln!("fictil-studio warning: failed to create open_studio tray menu item");
            return;
        };
        let Ok(quit_item) =
            MenuItem::with_id(app_handle, MENU_QUIT_APP_ID, labels.quit_app, true, None::<&str>)
        else {
            eprintln!("fictil-studio warning: failed to create quit_app tray menu item");
            return;
        };

        let Ok(menu) = Menu::with_items(app_handle, &[&toggle_item, &open_item, &quit_item]) else {
            eprintln!("fictil-studio warning: failed to build tray menu");
            return;
        };

        let icon = match Image::from_bytes(TRAY_ICON_PNG) {
            Ok(img) => img,
            Err(err) => {
                eprintln!("fictil-studio warning: failed to decode tray icon PNG: {err}");
                return;
            }
        };

        let builder = TrayIconBuilder::with_id(TRAY_ICON_ID)
            .icon(icon)
            .tooltip("Fictil · 软陶")
            .menu(&menu)
            .show_menu_on_left_click(false)
            .on_menu_event(|app, event| match event.id().as_ref() {
                MENU_TOGGLE_PILL_ID => handle_toggle_pill_action(app),
                MENU_OPEN_STUDIO_ID => show_or_create_studio_window(app, None),
                MENU_QUIT_APP_ID => {
                    if let Some(state) = app.try_state::<StudioState>() {
                        state.set_explicit_quit(true);
                    }
                    app.exit(0);
                }
                _ => {}
            })
            .on_tray_icon_event(|tray, event| {
                if matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                ) {
                    let app = tray.app_handle();
                    handle_tray_left_click(app);
                }
            });

        if let Err(err) = builder.build(app_handle) {
            eprintln!("fictil-studio warning: failed to create system tray icon: {err}");
            return;
        }

        *self.toggle_pill.lock().unwrap_or_else(|p| p.into_inner()) = Some(toggle_item);
        *self.open_studio.lock().unwrap_or_else(|p| p.into_inner()) = Some(open_item);
        *self.quit_app.lock().unwrap_or_else(|p| p.into_inner()) = Some(quit_item);
    }

    pub fn update_labels(&self, lang: UiLanguage, pill_enabled: bool) {
        let labels = labels_for_language(is_chinese_ui(lang), pill_enabled);
        let toggle = self
            .toggle_pill
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let open = self
            .open_studio
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let quit = self
            .quit_app
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(item) = toggle {
            let _ = item.set_text(labels.toggle_pill);
        }
        if let Some(item) = open {
            let _ = item.set_text(labels.open_studio);
        }
        if let Some(item) = quit {
            let _ = item.set_text(labels.quit_app);
        }
    }
}

pub fn refresh_tray_menu(app_handle: &AppHandle) {
    let Some(state) = app_handle.try_state::<StudioState>() else {
        return;
    };
    let lang = state.language();
    let pill_enabled = state.lifecycle_inputs().pill_enabled;
    if let Some(tray) = app_handle.try_state::<Arc<TrayController>>() {
        tray.update_labels(lang, pill_enabled);
    }
}

fn handle_tray_left_click(app_handle: &AppHandle) {
    show_or_create_studio_window(app_handle, None);
}

fn handle_toggle_pill_action(app_handle: &AppHandle) {
    let lifecycle = app_handle
        .try_state::<StudioState>()
        .map(|s| s.lifecycle_inputs());
    let Some(inputs) = lifecycle else {
        show_or_create_studio_window(app_handle, None);
        return;
    };
    if !inputs.fictil_root_configured {
        show_or_create_studio_window(app_handle, None);
        return;
    }
    if inputs.pill_enabled {
        if let Some(pill) = app_handle.try_state::<Arc<PillWindowController>>() {
            let controller = pill.inner().clone();
            let handle = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                controller.toggle_expanded(&handle);
            });
        }
        return;
    }

    // Pill is currently disabled while fictil_root is configured: persist pillEnabled=true and show it.
    let handle = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        let Some(state) = handle.try_state::<StudioState>() else {
            return;
        };
        let Ok(val) = rpc_call(&state, "update_settings", json!({ "pillEnabled": true })).await
        else {
            return;
        };
        let Ok(settings) = serde_json::from_value::<Settings>(val) else {
            return;
        };
        state.sync_from_settings(&settings);
        let configured = state.lifecycle_inputs().fictil_root_configured;
        if let Some(pill) = handle.try_state::<Arc<PillWindowController>>() {
            pill.inner().apply_settings(&handle, configured, &settings);
        }
        refresh_tray_menu(&handle);
        let _ = handle.emit(EVENT_SETTINGS_UPDATED, settings);
    });
}

pub fn capture_main_window_bounds(window: &tauri::Window) {
    if !window.is_visible().unwrap_or(false) {
        return;
    }
    if window.is_minimized().unwrap_or(false) {
        return;
    }
    let Some(state) = window.app_handle().try_state::<StudioState>() else {
        return;
    };
    if window.is_maximized().unwrap_or(false) {
        state.record_main_maximized(true);
        return;
    }
    let Ok(pos) = window.outer_position() else {
        return;
    };
    let Ok(size) = window.inner_size() else {
        return;
    };
    // Guard against Win32 off-screen sentinel coordinates (-32000) or collapsed sizes.
    if pos.x <= -30_000 || pos.y <= -30_000 || size.width < 320 || size.height < 240 {
        return;
    }
    state.record_main_bounds(MainWindowBounds {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
        maximized: false,
    });
}

fn bounds_visible_on_monitors(
    bounds: MainWindowBounds,
    monitors: &[(i32, i32, u32, u32)],
) -> bool {
    if monitors.is_empty() {
        return false;
    }
    let win_right = bounds.x.saturating_add(bounds.width as i32);
    let win_bottom = bounds.y.saturating_add(bounds.height as i32);
    let min_visible_px = 80;
    monitors.iter().any(|&(mx, my, mw, mh)| {
        let m_right = mx.saturating_add(mw as i32);
        let m_bottom = my.saturating_add(mh as i32);
        let overlap_w = win_right.min(m_right) - bounds.x.max(mx);
        let overlap_h = win_bottom.min(m_bottom) - bounds.y.max(my);
        overlap_w >= min_visible_px && overlap_h >= min_visible_px
    })
}

fn restore_or_center_main_window(win: &WebviewWindow, saved: Option<MainWindowBounds>) {
    if let Some(bounds) = saved {
        let monitors: Vec<(i32, i32, u32, u32)> = win
            .available_monitors()
            .unwrap_or_default()
            .into_iter()
            .map(|m| {
                let pos = m.position();
                let size = m.size();
                (pos.x, pos.y, size.width, size.height)
            })
            .collect();
        if bounds_visible_on_monitors(bounds, &monitors) {
            let _ = win.set_size(Size::Physical(PhysicalSize::new(
                bounds.width,
                bounds.height,
            )));
            let _ = win.set_position(Position::Physical(PhysicalPosition::new(
                bounds.x, bounds.y,
            )));
            if bounds.maximized {
                let _ = win.maximize();
            }
            return;
        }
    }
    let _ = win.center();
}

pub fn apply_main_backdrop(app_handle: &AppHandle) {
    if let Some(window) = app_handle.get_webview_window(MAIN_WINDOW_LABEL) {
        if let Ok(raw_hwnd) = window.hwnd() {
            let _ = apply_window_backdrop(
                raw_hwnd.0 as isize,
                BackdropKind::Mica,
                WindowCornerStyle::Round,
                is_system_dark(),
            );
        }
    }
}

pub fn show_or_create_studio_window(app_handle: &AppHandle, action: Option<String>) {
    if let Some(state) = app_handle.try_state::<StudioState>() {
        if state.lifecycle_inputs().explicit_quit {
            return;
        }
        // Cancel any pending CloseRequested destroy queued before this reopen request.
        state.bump_main_close_gen();
    }
    let normalized_action = action
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let handle = app_handle.clone();
    let _ = app_handle.run_on_main_thread(move || {
        show_or_create_studio_window_on_main_thread(&handle, normalized_action);
    });
}

fn show_or_create_studio_window_on_main_thread(app_handle: &AppHandle, action: Option<String>) {
    if app_handle
        .try_state::<StudioState>()
        .is_some_and(|s| s.lifecycle_inputs().explicit_quit)
    {
        return;
    }

    if let Some(existing) = app_handle.get_webview_window(MAIN_WINDOW_LABEL) {
        apply_main_backdrop(app_handle);
        let _ = existing.unminimize();
        let _ = existing.show();
        let _ = existing.set_focus();
        if let Some(act) = action {
            let _ = app_handle.emit_to(
                MAIN_WINDOW_LABEL,
                EVENT_STUDIO_ACTION,
                json!({ "action": act }),
            );
        }
        return;
    }

    // Store action for deterministic consumption by `take_pending_studio_action` on cold mount.
    let stored_action = action.is_some();
    if let (Some(state), Some(act)) = (app_handle.try_state::<StudioState>(), action) {
        state.set_pending_studio_action(Some(act));
    }

    let saved_bounds = app_handle
        .try_state::<StudioState>()
        .and_then(|s| s.last_main_bounds());

    let built = WebviewWindowBuilder::new(
        app_handle,
        MAIN_WINDOW_LABEL,
        WebviewUrl::App(PathBuf::from("index.html")),
    )
    .title("Fictil · 软陶")
    .inner_size(1120.0, 760.0)
    .min_inner_size(820.0, 600.0)
    .center()
    .decorations(false)
    .resizable(true)
    .visible(false)
    .build();

    match built {
        Ok(win) => {
            restore_or_center_main_window(&win, saved_bounds);
            if let Ok(raw_hwnd) = win.hwnd() {
                let _ = apply_window_backdrop(
                    raw_hwnd.0 as isize,
                    BackdropKind::Mica,
                    WindowCornerStyle::Round,
                    is_system_dark(),
                );
            }
            let _ = win.show();
            let _ = win.set_focus();
        }
        Err(err) => {
            if stored_action && app_handle.get_webview_window(MAIN_WINDOW_LABEL).is_none() {
                if let Some(state) = app_handle.try_state::<StudioState>() {
                    state.set_pending_studio_action(None);
                }
            }
            eprintln!("fictil-studio warning: failed to recreate main window: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_policy_destroys_main_when_resident_and_exits_when_disabled() {
        // explicit_quit always exits even if everything else is enabled.
        for fictil_root_configured in [false, true] {
            for pill_enabled in [false, true] {
                for tray_keep_alive in [false, true] {
                    let inputs = ClosePolicyInputs {
                        explicit_quit: true,
                        fictil_root_configured,
                        pill_enabled,
                        tray_keep_alive,
                    };
                    assert_eq!(evaluate_close_policy(inputs), CloseDecision::ExitProcess);
                    assert!(!should_keep_resident(inputs));
                }
            }
        }

        // Unconfigured fictil_root always exits to avoid invisible onboarding traps.
        for pill_enabled in [false, true] {
            for tray_keep_alive in [false, true] {
                let inputs = ClosePolicyInputs {
                    explicit_quit: false,
                    fictil_root_configured: false,
                    pill_enabled,
                    tray_keep_alive,
                };
                assert_eq!(evaluate_close_policy(inputs), CloseDecision::ExitProcess);
                assert!(!should_keep_resident(inputs));
            }
        }

        // Configured + pill enabled destroys main WebView and keeps process resident.
        let pill_only = ClosePolicyInputs {
            explicit_quit: false,
            fictil_root_configured: true,
            pill_enabled: true,
            tray_keep_alive: false,
        };
        assert_eq!(
            evaluate_close_policy(pill_only),
            CloseDecision::DestroyMainAndKeepResident
        );
        assert!(should_keep_resident(pill_only));

        // Configured + !pill_enabled + tray_keep_alive keeps pure-Rust tray resident.
        let tray_only = ClosePolicyInputs {
            explicit_quit: false,
            fictil_root_configured: true,
            pill_enabled: false,
            tray_keep_alive: true,
        };
        assert_eq!(
            evaluate_close_policy(tray_only),
            CloseDecision::DestroyMainAndKeepResident
        );
        assert!(should_keep_resident(tray_only));

        // Configured + both enabled stays resident.
        let both = ClosePolicyInputs {
            explicit_quit: false,
            fictil_root_configured: true,
            pill_enabled: true,
            tray_keep_alive: true,
        };
        assert_eq!(
            evaluate_close_policy(both),
            CloseDecision::DestroyMainAndKeepResident
        );
        assert!(should_keep_resident(both));

        // Configured + both disabled still minimizes main to the system tray until explicit quit.
        let neither = ClosePolicyInputs {
            explicit_quit: false,
            fictil_root_configured: true,
            pill_enabled: false,
            tray_keep_alive: false,
        };
        assert_eq!(
            evaluate_close_policy(neither),
            CloseDecision::DestroyMainAndKeepResident
        );
        assert!(should_keep_resident(neither));
    }

    #[test]
    fn startup_visibility_respects_minimized_to_pill_and_onboarding() {
        assert!(should_show_main_on_startup(false, true, true, true));
        assert!(should_show_main_on_startup(true, false, true, true));
        assert!(!should_show_main_on_startup(true, true, true, false));
        assert!(!should_show_main_on_startup(true, true, false, true));
        assert!(should_show_main_on_startup(true, true, false, false));

        assert!(!parse_minimized_to_pill_arg(["fictil-studio.exe".into()]));
        assert!(parse_minimized_to_pill_arg([
            "fictil-studio.exe".into(),
            "--minimized-to-pill".into(),
        ]));
    }

    #[test]
    fn saved_main_bounds_visibility_rejects_disconnected_monitors_and_preserves_normal_rect() {
        let monitors = [(0, 0, 1920, 1080)];
        let on_screen = MainWindowBounds {
            x: 240,
            y: 120,
            width: 1120,
            height: 760,
            maximized: false,
        };
        assert!(bounds_visible_on_monitors(on_screen, &monitors));

        let off_disconnected_monitor = MainWindowBounds {
            x: 2400,
            y: 120,
            width: 1120,
            height: 760,
            maximized: false,
        };
        assert!(!bounds_visible_on_monitors(
            off_disconnected_monitor,
            &monitors
        ));

        let state = StudioState::new("pipe".into(), "client".into());
        state.record_main_bounds(on_screen);
        state.record_main_maximized(true);
        let saved = state.last_main_bounds().unwrap();
        assert_eq!(saved.x, 240);
        assert_eq!(saved.y, 120);
        assert!(saved.maximized);
    }
}
