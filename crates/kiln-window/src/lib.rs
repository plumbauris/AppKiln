pub mod aumid;
pub mod bridge;
pub mod capture;
pub mod dpi;
pub mod geometry;
pub mod tracker;

pub use aumid::{app_aumid, get_process_aumid, set_process_aumid, AUMID_PREFIX};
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
pub use geometry::{compute_companion_dock_rect, DockPlacement, DockSide, RectPx};
pub use tracker::{NativeWindowTracker, WindowTrackerEvent};
