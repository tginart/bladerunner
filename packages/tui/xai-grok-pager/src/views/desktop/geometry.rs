//! Purpose: Place windows on a terminal cell grid and keep title bars reachable.

use ratatui::layout::{Position, Rect};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Placement {
    #[default]
    Floating,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Maximized,
}

/// Floating geometry is relative to the workspace, so a chat rail can open or close.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) struct Geometry {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub placement: Placement,
    pub restore: Placement,
}

impl Geometry {
    pub fn new(bounds: Rect, index: usize) -> Self {
        Self {
            x: 2 + (index % 5) as u16 * 3,
            y: 1 + (index % 5) as u16,
            width: ((u32::from(bounds.width) * 2 / 3) as u16).max(38),
            height: ((u32::from(bounds.height) * 2 / 3) as u16).max(10),
            placement: Placement::Floating,
            restore: Placement::Floating,
        }
    }

    pub fn maximize(&mut self) {
        if self.placement == Placement::Maximized {
            self.placement = self.restore;
        } else {
            self.restore = self.placement;
            self.placement = Placement::Maximized;
        }
    }

    /// Purpose: Assign each cell of an odd-sized split to exactly one half.
    /// Input: The usable bounds, including their origin. Output: A clipped window.
    pub fn rect(&self, area: Rect) -> Rect {
        use Placement::*;
        let p = self.placement;
        if p == Floating {
            let w = self.width.max(16).min(area.width);
            let h = self.height.max(4).min(area.height);
            return Rect::new(
                area.x + self.x.min(area.width - w),
                area.y + self.y.min(area.height - h),
                w,
                h,
            );
        }
        let mut rect = area;
        if matches!(p, Left | TopLeft | BottomLeft) {
            rect.width /= 2;
        } else if matches!(p, Right | TopRight | BottomRight) {
            rect.x += area.width / 2;
            rect.width -= area.width / 2;
        }
        if matches!(p, Top | TopLeft | TopRight) {
            rect.height /= 2;
        } else if matches!(p, Bottom | BottomLeft | BottomRight) {
            rect.y += area.height / 2;
            rect.height -= area.height / 2;
        }
        rect
    }
}

/// The chat initially shares the right side of the desktop. Its placement
/// belongs to the session, so reopening the avatar restores the same frame.
#[derive(Clone, Copy, Default, Debug, Serialize, Deserialize)]
pub(super) struct ChatLayout {
    pub width: Option<u16>,
    pub floating: Option<Geometry>,
}

impl ChatLayout {
    pub fn float(&mut self, area: Rect) -> &mut Geometry {
        let rail = self.rect(area);
        self.floating.get_or_insert_with(|| {
            let mut geometry = Geometry::new(area, 0);
            geometry.width = rail.width.max(40);
            geometry.height = ((u32::from(area.height) * 2 / 3) as u16).max(12);
            geometry.x = area.width.saturating_sub(geometry.width);
            geometry
        })
    }

    pub fn rect(self, area: Rect) -> Rect {
        if let Some(g) = self.floating {
            return g.rect(area);
        }
        let width = if area.width < 64 {
            area.width
        } else {
            self.width
                .unwrap_or((area.width / 3).max(32) + 1)
                .clamp(32, area.width - 24)
        };
        Rect::new(area.right() - width, area.y, width, area.height)
    }
}

#[derive(Clone, Copy)]
pub(super) enum DragKind {
    Move,
    Resize {
        left: bool,
        right: bool,
        top: bool,
        bottom: bool,
    },
    Divider,
}

#[derive(Clone, Copy)]
pub(super) struct Drag {
    pub window: Option<Uuid>,
    pub last: Position,
    pub kind: DragKind,
    pub start: Position,
    pub initial: Rect,
    pub restore_size: Option<(u16, u16)>,
}

impl Drag {
    /// Compute each frame from the original press. Keep the opposite resize
    /// edge stationary even after the pointer moves beyond the desktop.
    pub fn rect(self, bounds: Rect, pos: Position, minimum: (u16, u16)) -> Rect {
        let initial = self.initial;
        let dx = i32::from(pos.x) - i32::from(self.start.x);
        let dy = i32::from(pos.y) - i32::from(self.start.y);
        let x = initial.x.saturating_sub(bounds.x).min(bounds.width);
        let y = initial.y.saturating_sub(bounds.y).min(bounds.height);
        let clamp = |n: i32, lo: u16, hi: u16| n.clamp(i32::from(lo), i32::from(hi)) as u16;
        if let DragKind::Resize {
            left,
            right,
            top,
            bottom,
        } = self.kind
        {
            let end_x = x.saturating_add(initial.width).min(bounds.width);
            let end_y = y.saturating_add(initial.height).min(bounds.height);
            let x = if left {
                clamp(i32::from(x) + dx, 0, end_x.saturating_sub(minimum.0))
            } else {
                x
            };
            let y = if top {
                clamp(i32::from(y) + dy, 0, end_y.saturating_sub(minimum.1))
            } else {
                y
            };
            let end_x = if right {
                clamp(
                    i32::from(end_x) + dx,
                    x.saturating_add(minimum.0).min(bounds.width),
                    bounds.width,
                )
            } else {
                end_x
            };
            let end_y = if bottom {
                clamp(
                    i32::from(end_y) + dy,
                    y.saturating_add(minimum.1).min(bounds.height),
                    bounds.height,
                )
            } else {
                end_y
            };
            return Rect::new(x, y, end_x - x, end_y - y);
        }
        let (w, h) = self.restore_size.unwrap_or((initial.width, initial.height));
        let (w, h) = (w.min(bounds.width), h.min(bounds.height));
        let anchor = if self.restore_size.is_some() {
            (u32::from(self.start.x.saturating_sub(initial.x)) * u32::from(w)
                / u32::from(initial.width.max(1))) as u16
        } else {
            self.start.x.saturating_sub(initial.x)
        };
        Rect::new(
            clamp(
                i32::from(pos.x) - i32::from(bounds.x) - i32::from(anchor),
                0,
                bounds.width - w,
            ),
            clamp(i32::from(y) + dy, 0, bounds.height - h),
            w,
            h,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarters_cover_odd_workspace_and_restore_after_maximize() {
        let area = Rect::new(4, 3, 81, 25);
        let mut g = Geometry::new(area, 0);
        let mut cells = 0;
        for p in [
            Placement::TopLeft,
            Placement::TopRight,
            Placement::BottomLeft,
            Placement::BottomRight,
        ] {
            g.placement = p;
            let rect = g.rect(area);
            cells += rect.area();
            g.maximize();
            assert_eq!(g.rect(area), area);
            g.maximize();
            assert_eq!(g.rect(area), rect);
        }
        assert_eq!(cells, area.area());
    }
}
