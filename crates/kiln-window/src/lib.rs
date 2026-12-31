pub mod aumid;
pub mod backdrop;
pub mod bridge;
pub mod capture;
pub mod dpi;
pub mod fullscreen;
pub mod geometry;
pub mod pill_geometry;
pub mod tracker;
pub mod wallpaper_theme;

pub use aumid::{app_aumid, get_process_aumid, set_process_aumid, AUMID_PREFIX};
pub use backdrop::{
    apply_window_backdrop, backdrop_support_for_build, detect_windows_build, BackdropKind,
    WindowCornerStyle, WindowsBackdropSupport,
};
pub use bridge::{
    BorderStyle, BrowserErrorEntry, BrowserErrorKind, CaptureSource, ElementRect,
    OverlayRunnerConfig, PickedElementInfo, RunnerEventPayload, ScreenshotCapture, WebRunnerConfig,
    WindowBoundsSnapshot, WindowBridge, WindowError, WindowMode, DEFAULT_BORDER_WIDTH_PX,
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, MAX_BORDER_WIDTH_PX, MIN_BORDER_WIDTH_PX,
};
pub use capture::{capture_window_png, MAX_CAPTURE_PNG_BYTES};
pub use dpi::{
    enable_per_monitor_v2_dpi, find_top_level_window_for_pids, get_extended_frame_bounds,
    get_monitor_work_area, get_window_dpi,
};
pub use fullscreen::{detect_fullscreen_occlusion, is_fullscreen_occlusion, FullscreenCheckInputs};
pub use geometry::{compute_companion_dock_rect, DockPlacement, DockSide, RectPx};
pub use pill_geometry::{compute_pill_dock_rect, compute_pill_rect, PillVisualState};
pub use tracker::{NativeWindowTracker, WindowTrackerEvent};
pub use wallpaper_theme::{
    compute_theme_tokens_from_rgb, contrast_ratio, extract_dominant_rgb_from_rgba,
    sample_system_wallpaper_theme, sample_wallpaper_file, warm_clay_fallback_tokens,
    ThemeTokenSource, WallpaperThemeTokens, MAX_WALLPAPER_BYTES,
};
