use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::RECT;

/// Physical-pixel rectangle using Win32 screen coordinates (may be negative on multi-monitor setups).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RectPx {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectPx {
    pub fn width(self) -> i32 {
        self.right.saturating_sub(self.left).max(0)
    }

    pub fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top).max(0)
    }

    pub fn is_valid(self) -> bool {
        self.right > self.left && self.bottom > self.top
    }
}

impl From<RECT> for RectPx {
    fn from(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

/// Which side of the target window (or monitor work area) the companion panel docks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockSide {
    Right,
    Left,
    FloatRight,
}

/// Computed physical-pixel rectangle and chosen side for the magnetic companion panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockPlacement {
    pub rect: RectPx,
    pub side: DockSide,
}

/// Minimum target window logical width (at 96 DPI) required before auto-tiling activates.
pub const AUTO_TILE_MIN_TARGET_LOGICAL_WIDTH: i32 = 480;
/// Minimum Companion window logical width (at 96 DPI) required before auto-tiling activates.
pub const AUTO_TILE_MIN_COMPANION_LOGICAL_WIDTH: i32 = 340;
/// Lower clamp for Companion logical width (at 96 DPI) during 66/34 auto-tiling.
pub const AUTO_TILE_COMPANION_MIN_CLAMP_LOGICAL_WIDTH: i32 = 360;
/// Upper clamp for Companion logical width (at 96 DPI) during 66/34 auto-tiling.
pub const AUTO_TILE_COMPANION_MAX_CLAMP_LOGICAL_WIDTH: i32 = 460;
/// Outer monitor work-area margin (logical px at 96 DPI) applied to auto-tiled windows.
pub const AUTO_TILE_MARGIN_LOGICAL_PX: i32 = 8;
/// Default physical-pixel tolerance used to check whether the user manually moved a tiled window.
pub const AUTO_TILE_RESTORE_TOLERANCE_PX: i32 = 24;

/// Computed side-by-side physical-pixel rectangles for temporary auto-tiling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoTilePlan {
    pub target_rect: RectPx,
    pub companion_rect: RectPx,
}

/// Serializable snapshot of a target window's Win32 placement captured before temporary auto-tiling.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedWindowPlacement {
    pub hwnd: usize,
    pub pid: u32,
    pub flags: u32,
    pub show_cmd: u32,
    pub min_position: (i32, i32),
    pub max_position: (i32, i32),
    pub normal_rect: RectPx,
    pub tiled_target_rect: RectPx,
}

fn scale_logical_px(logical_px: i32, dpi: u32) -> i32 {
    let effective_dpi = if dpi == 0 { 96 } else { dpi };
    (f64::from(logical_px) * f64::from(effective_dpi) / 96.0).round() as i32
}

/// Computes a temporary side-by-side auto-tile layout for `(target, companion)` when magnetic
/// side docking cannot fit without overlapping the target window.
///
/// Returns `None` when:
/// - `!is_maximized` and `compute_companion_dock_rect` already fits on `DockSide::Right` or
///   `DockSide::Left` (pure magnetic docking needs no target resize);
/// - the monitor `work_area` is narrower than `480dp + 340dp + gap + 2 * 8dp` (narrow screens
///   fall back to floating Companion rather than squishing the target window).
pub fn compute_auto_tile_pair(
    target: RectPx,
    work_area: RectPx,
    is_maximized: bool,
    desired_companion_width: i32,
    gap_px: i32,
    dpi: u32,
) -> Option<AutoTilePlan> {
    if !target.is_valid() || !work_area.is_valid() {
        return None;
    }

    let gap = gap_px.max(0);
    if !is_maximized {
        let dock = compute_companion_dock_rect(target, work_area, desired_companion_width, gap);
        if matches!(dock.side, DockSide::Right | DockSide::Left) {
            return None;
        }
    }

    let margin = scale_logical_px(AUTO_TILE_MARGIN_LOGICAL_PX, dpi).max(0);
    let min_target_w = scale_logical_px(AUTO_TILE_MIN_TARGET_LOGICAL_WIDTH, dpi);
    let min_companion_w = scale_logical_px(AUTO_TILE_MIN_COMPANION_LOGICAL_WIDTH, dpi);
    let inner_w = work_area.width().saturating_sub(margin.saturating_mul(2));
    let inner_h = work_area.height().saturating_sub(margin.saturating_mul(2));
    let available_for_windows = inner_w.saturating_sub(gap);

    if inner_h <= 0 || available_for_windows < min_target_w.saturating_add(min_companion_w) {
        return None;
    }

    let ratio_companion_w = (f64::from(inner_w) * 0.34).round() as i32;
    let clamp_min = scale_logical_px(AUTO_TILE_COMPANION_MIN_CLAMP_LOGICAL_WIDTH, dpi);
    let clamp_max = scale_logical_px(AUTO_TILE_COMPANION_MAX_CLAMP_LOGICAL_WIDTH, dpi);
    let max_companion_by_target = available_for_windows.saturating_sub(min_target_w);
    let companion_w = ratio_companion_w
        .clamp(clamp_min, clamp_max)
        .min(max_companion_by_target)
        .max(min_companion_w);
    let target_w = available_for_windows.saturating_sub(companion_w);
    if target_w < min_target_w || companion_w < min_companion_w {
        return None;
    }

    let top = work_area.top.saturating_add(margin);
    let bottom = work_area.bottom.saturating_sub(margin);
    let target_left = work_area.left.saturating_add(margin);
    let target_right = target_left.saturating_add(target_w);
    let companion_left = target_right.saturating_add(gap);
    let companion_right = companion_left.saturating_add(companion_w);

    Some(AutoTilePlan {
        target_rect: RectPx {
            left: target_left,
            top,
            right: target_right,
            bottom,
        },
        companion_rect: RectPx {
            left: companion_left,
            top,
            right: companion_right,
            bottom,
        },
    })
}

/// Returns `true` when every edge of `current` is within `tolerance_px` of `expected`.
pub fn is_rect_within_tolerance(current: RectPx, expected: RectPx, tolerance_px: i32) -> bool {
    let tol = i64::from(tolerance_px.max(0));
    (i64::from(current.left) - i64::from(expected.left)).abs() <= tol
        && (i64::from(current.top) - i64::from(expected.top)).abs() <= tol
        && (i64::from(current.right) - i64::from(expected.right)).abs() <= tol
        && (i64::from(current.bottom) - i64::from(expected.bottom)).abs() <= tol
}

/// Computes the deterministic companion panel placement in physical pixels.
///
/// Prefers docking immediately to the right of `target`, automatically flips to the left when
/// there is not enough space on the right, and floats flush with the right edge of `work_area`
/// when neither side fits (e.g. maximized or narrow screens). Vertical bounds are clamped to
/// `work_area`.
pub fn compute_companion_dock_rect(
    target: RectPx,
    work_area: RectPx,
    companion_width: i32,
    gap_px: i32,
) -> DockPlacement {
    let work_w = work_area.width();
    let work_h = work_area.height();
    let gap = gap_px.max(0);
    let width = companion_width.min(work_w).max(260.min(work_w));
    let min_height = 420.min(work_h);

    let desired_height = target.height().max(min_height).min(work_h);
    let mut top = target.top.max(work_area.top);
    let mut bottom = top.saturating_add(desired_height);
    if bottom > work_area.bottom {
        bottom = work_area.bottom;
        top = bottom.saturating_sub(desired_height).max(work_area.top);
    }

    if let (Some(right_left), Some(right_right)) = (
        target.right.checked_add(gap),
        target.right.checked_add(gap).and_then(|l| l.checked_add(width)),
    ) {
        if right_left >= work_area.left && right_right <= work_area.right {
            return DockPlacement {
                rect: RectPx {
                    left: right_left,
                    top,
                    right: right_right,
                    bottom,
                },
                side: DockSide::Right,
            };
        }
    }

    if let (Some(left_right), Some(left_left)) = (
        target.left.checked_sub(gap),
        target.left.checked_sub(gap).and_then(|r| r.checked_sub(width)),
    ) {
        if left_left >= work_area.left && left_right <= work_area.right {
            return DockPlacement {
                rect: RectPx {
                    left: left_left,
                    top,
                    right: left_right,
                    bottom,
                },
                side: DockSide::Left,
            };
        }
    }

    let float_right = work_area.right;
    let float_left = float_right.saturating_sub(width).max(work_area.left);
    DockPlacement {
        rect: RectPx {
            left: float_left,
            top,
            right: float_right,
            bottom,
        },
        side: DockSide::FloatRight,
    }
}
