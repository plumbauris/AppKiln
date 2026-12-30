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
