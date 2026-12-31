use crate::geometry::RectPx;
use serde::{Deserialize, Serialize};

const DEFAULT_DPI: u32 = 96;
const COLLAPSED_WIDTH_DP: i32 = 280;
const COLLAPSED_HEIGHT_DP: i32 = 44;
const COLLAPSED_TOP_OFFSET_DP: i32 = 8;
const AUTO_HIDDEN_WIDTH_DP: i32 = 120;
const AUTO_HIDDEN_HEIGHT_DP: i32 = 6;
const EXPANDED_WIDTH_DP: i32 = 580;
const EXPANDED_HEIGHT_DP: i32 = 460;
const EXPANDED_MARGIN_DP: i32 = 8;

/// Visual state of the floating Kiln Pill surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PillVisualState {
    Collapsed,
    AutoHiddenEdge,
    Expanded,
}

fn dp_to_px(dp: i32, dpi: u32) -> i32 {
    let safe_dpi = if dpi == 0 { DEFAULT_DPI } else { dpi };
    ((i64::from(dp) * i64::from(safe_dpi) + 48) / 96) as i32
}

/// Computes the physical-pixel bounding rectangle for the Kiln Pill inside `work_area`.
///
/// Always horizontally centers relative to `work_area` and clamps dimensions so the surface never
/// escapes the monitor work area or overlaps a top- or left-edge taskbar.
pub fn compute_pill_rect(work_area: RectPx, dpi: u32, state: PillVisualState) -> RectPx {
    let work_w = work_area.width();
    let work_h = work_area.height();
    if work_w <= 0 || work_h <= 0 {
        return work_area;
    }

    match state {
        PillVisualState::Collapsed => {
            let width = dp_to_px(COLLAPSED_WIDTH_DP, dpi).min(work_w).max(1);
            let height = dp_to_px(COLLAPSED_HEIGHT_DP, dpi).min(work_h).max(1);
            let top_offset = dp_to_px(COLLAPSED_TOP_OFFSET_DP, dpi)
                .min(work_h.saturating_sub(height))
                .max(0);
            let left = work_area.left.saturating_add((work_w - width) / 2);
            let top = work_area.top.saturating_add(top_offset);
            RectPx {
                left,
                top,
                right: left.saturating_add(width),
                bottom: top.saturating_add(height),
            }
        }
        PillVisualState::AutoHiddenEdge => {
            let width = dp_to_px(AUTO_HIDDEN_WIDTH_DP, dpi).min(work_w).max(1);
            let height = dp_to_px(AUTO_HIDDEN_HEIGHT_DP, dpi).min(work_h).max(1);
            let left = work_area.left.saturating_add((work_w - width) / 2);
            let top = work_area.top;
            RectPx {
                left,
                top,
                right: left.saturating_add(width),
                bottom: top.saturating_add(height),
            }
        }
        PillVisualState::Expanded => {
            let margin = dp_to_px(EXPANDED_MARGIN_DP, dpi).max(0);
            let eff_margin_x = margin.min((work_w - 1) / 2);
            let eff_margin_y = margin.min((work_h - 1) / 2);
            let inner_w = work_w - eff_margin_x * 2;
            let inner_h = work_h - eff_margin_y * 2;
            let width = dp_to_px(EXPANDED_WIDTH_DP, dpi).min(inner_w).max(1);
            let height = dp_to_px(EXPANDED_HEIGHT_DP, dpi).min(inner_h).max(1);
            let left = work_area
                .left
                .saturating_add(eff_margin_x)
                .saturating_add((inner_w - width) / 2);
            let top = work_area.top.saturating_add(eff_margin_y);
            RectPx {
                left,
                top,
                right: left.saturating_add(width),
                bottom: top.saturating_add(height),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dp_px(dp: i32, dpi: u32) -> i32 {
        ((dp as i64 * dpi as i64 + 48) / 96) as i32
    }

    #[test]
    fn pill_rects_center_top_and_clamp_on_narrow_and_high_dpi_work_areas() {
        let standard = RectPx {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let top_taskbar = RectPx {
            left: 0,
            top: 48,
            right: 1920,
            bottom: 1080,
        };
        let left_taskbar = RectPx {
            left: 64,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let narrow = RectPx {
            left: 0,
            top: 0,
            right: 600,
            bottom: 420,
        };

        for dpi in [96u32, 120, 144, 192] {
            for work_area in [standard, top_taskbar, left_taskbar, narrow] {
                let collapsed = compute_pill_rect(work_area, dpi, PillVisualState::Collapsed);
                let hidden = compute_pill_rect(work_area, dpi, PillVisualState::AutoHiddenEdge);
                let expanded = compute_pill_rect(work_area, dpi, PillVisualState::Expanded);

                for rect in [collapsed, hidden, expanded] {
                    assert!(rect.is_valid(), "invalid rect {:?} at dpi {dpi}", rect);
                    assert!(rect.left >= work_area.left);
                    assert!(rect.top >= work_area.top);
                    assert!(rect.right <= work_area.right);
                    assert!(rect.bottom <= work_area.bottom);

                    let center_diff = ((rect.left + rect.right) - (work_area.left + work_area.right)).abs();
                    assert!(
                        center_diff <= 1,
                        "rect {:?} not centered in {:?} at dpi {dpi}",
                        rect,
                        work_area
                    );
                }

                assert_eq!(hidden.top, work_area.top);
                assert_eq!(hidden.height(), dp_px(6, dpi).min(work_area.height()));

                if work_area != narrow {
                    assert_eq!(collapsed.width(), dp_px(280, dpi));
                    assert_eq!(collapsed.height(), dp_px(44, dpi));
                    assert_eq!(collapsed.top, work_area.top + dp_px(8, dpi));
                    assert_eq!(hidden.width(), dp_px(120, dpi));
                    assert_eq!(expanded.width(), dp_px(580, dpi));
                    assert_eq!(expanded.height(), dp_px(460, dpi));
                    assert!(expanded.top >= work_area.top + dp_px(8, dpi));
                }
            }
        }

        // Top taskbar specifically must never be overlapped.
        let top_expanded = compute_pill_rect(top_taskbar, 96, PillVisualState::Expanded);
        assert_eq!(top_expanded.top, 56);
        assert_eq!(top_expanded.bottom, 516);

        // Narrow 600x420 at 96 DPI clamps expanded height to fit with 8dp margin.
        let narrow_expanded = compute_pill_rect(narrow, 96, PillVisualState::Expanded);
        assert_eq!(narrow_expanded.top, 8);
        assert_eq!(narrow_expanded.bottom, 412);
        assert!(narrow_expanded.left >= 8);
        assert!(narrow_expanded.right <= 592);
    }
}
