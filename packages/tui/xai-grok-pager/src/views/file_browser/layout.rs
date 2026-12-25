/*
Purpose: Choose where the file browser sits inside the conversation area.
Input: The selected layout, the conversation area, and the scrollbar gutter width.
Output: The browser rectangle and the rectangle left for the conversation.
*/

use crossterm::event::{MouseButton, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;

use crate::theme::Theme;

/// Smallest conversation area (cols × rows) that a split may leave.
pub(super) const MIN_SPLIT_WIDTH: u16 = 80;
const MIN_SPLIT_HEIGHT: u16 = 12;

/// Where the browser sits relative to the conversation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BrowserLayout {
    #[default]
    Full,
    Top,
    Left,
    Right,
    Bottom,
}

impl BrowserLayout {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Full => Self::Top,
            Self::Top => Self::Left,
            Self::Left => Self::Right,
            Self::Right => Self::Bottom,
            Self::Bottom => Self::Full,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Full => "Full",
            Self::Top => "Top",
            Self::Left => "Left",
            Self::Right => "Right",
            Self::Bottom => "Bottom",
        }
    }
}

/*
Purpose: Size a side pane and track the divider while the mouse drags it.
Input: The host rectangle, layout, and terminal mouse coordinates.
Output: Pane rectangles and a width share that survives terminal resizes.
*/
#[derive(Default)]
pub(crate) struct SideDivider {
    width_per_mille: Option<u16>,
    bounds: Rect,
    area: Rect,
    pub(crate) dragging: bool,
}

impl SideDivider {
    pub(crate) fn clear(&mut self) {
        self.area = Rect::default();
        self.dragging = false;
    }

    pub(crate) fn place(
        &mut self,
        layout: BrowserLayout,
        bounds: Rect,
        gutter: u16,
    ) -> (Rect, Option<Rect>) {
        let share = self.width_per_mille.unwrap_or(500).clamp(350, 650);
        let (files, chat) = split_area(layout, bounds, gutter, share);
        if chat.is_some() && matches!(layout, BrowserLayout::Left | BrowserLayout::Right) {
            let x = if layout == BrowserLayout::Left {
                files.right()
            } else {
                files.x - 1
            };
            self.place_at(bounds, x);
        } else {
            self.clear();
        }
        (files, chat)
    }

    /*
    Purpose: Keep the automatic sidebar width until the user moves the divider.
    Input: The window bounds, default sidebar width and minimum pane widths.
    Output: The sidebar width, including the divider in its last column.
    */
    pub(crate) fn place_sidebar(
        &mut self,
        bounds: Rect,
        default_width: u16,
        min_width: u16,
        min_chat_width: u16,
    ) -> u16 {
        let width = self
            .width_per_mille
            .map(|share| scaled_width(bounds.width, share).saturating_add(1))
            .unwrap_or(default_width)
            .clamp(min_width, bounds.width - min_chat_width);
        self.place_at(bounds, bounds.x + width - 1);
        width
    }

    fn place_at(&mut self, bounds: Rect, x: u16) {
        self.bounds = bounds;
        self.area = Rect::new(x, bounds.y, 1, bounds.height);
    }

    /*
    Purpose: Resize only the divider that received the initial left press.
    Input: The active layout and a mouse event in screen coordinates.
    Output: True when the divider owns the event.
    */
    pub(crate) fn handle_mouse(
        &mut self,
        layout: BrowserLayout,
        kind: MouseEventKind,
        point: Position,
    ) -> bool {
        let over_divider = self.area.contains(point);
        match kind {
            MouseEventKind::Down(MouseButton::Left) => self.dragging = over_divider,
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
                if self.dragging =>
            {
                let width = if layout == BrowserLayout::Right {
                    self.bounds
                        .right()
                        .saturating_sub(point.x.saturating_add(1))
                } else {
                    point.x.saturating_sub(self.bounds.x)
                };
                let total = u32::from(self.bounds.width);
                let share = (u32::from(width) * 1000 + total / 2) / total;
                self.width_per_mille = Some(share.min(1000) as u16);
                self.dragging = kind == MouseEventKind::Drag(MouseButton::Left);
                return true;
            }
            MouseEventKind::Moved => self.dragging = false,
            _ => return false,
        }
        over_divider
    }

    pub(crate) fn render(&self, buf: &mut Buffer, pointer: Option<(u16, u16)>) {
        let area = self.area.intersection(buf.area);
        if area.is_empty() {
            return;
        }
        let theme = Theme::current();
        let hovered = pointer.is_some_and(|p| area.contains(p.into()));
        let color = if hovered || self.dragging {
            theme.path
        } else {
            theme.gray
        };
        let style = Style::default().fg(color).bg(theme.bg_base);
        for y in area.y..area.bottom() {
            let symbol = if y == area.y + area.height / 2 {
                "┋"
            } else {
                "│"
            };
            buf[(area.x, y)].set_symbol(symbol).set_style(style);
        }
    }
}

fn scaled_width(total: u16, share: u16) -> u16 {
    ((u32::from(total) * u32::from(share) + 499) / 1000) as u16
}

/*
Purpose: Split the conversation area between the browser and the conversation.
Input: The layout, the conversation area, and the scrollbar columns right of it.
Output: The browser area, and the conversation area when the layout is a split.
Method:
    1. Full, or an area too small to split, gives the whole area to the browser.
    2. Top and Bottom give one half to the browser and leave one gap row.
    3. Left and Right use the selected width share and leave one divider column.
Note: Right also keeps the scrollbar gutter clear of the browser.
*/
fn split_area(
    layout: BrowserLayout,
    area: Rect,
    scrollbar_gutter: u16,
    width_per_mille: u16,
) -> (Rect, Option<Rect>) {
    let is_vertical_split = matches!(layout, BrowserLayout::Left | BrowserLayout::Right);
    let is_too_small = match layout {
        BrowserLayout::Full => true,
        BrowserLayout::Top | BrowserLayout::Bottom => area.height < MIN_SPLIT_HEIGHT,
        _ => area.width < MIN_SPLIT_WIDTH || area.height == 0,
    };
    if is_too_small {
        return (area, None);
    }
    if !is_vertical_split {
        let browser_height = area.height / 2;
        let conversation_height = area.height - browser_height - 1;
        let bottom = layout == BrowserLayout::Bottom;
        let browser = Rect {
            y: if bottom {
                area.bottom() - browser_height
            } else {
                area.y
            },
            height: browser_height,
            ..area
        };
        let conversation = Rect {
            y: if bottom { area.y } else { browser.bottom() + 1 },
            height: conversation_height,
            ..area
        };
        return (browser, Some(conversation));
    }
    let browser_width = scaled_width(area.width, width_per_mille);
    let conversation_width = area.width - browser_width - 1;
    if layout == BrowserLayout::Left {
        let browser = Rect {
            width: browser_width,
            ..area
        };
        let conversation = Rect {
            x: area.x + browser_width + 1,
            width: conversation_width,
            ..area
        };
        return (browser, Some(conversation));
    }
    let browser = Rect {
        x: area.right() - browser_width,
        width: browser_width,
        ..area
    };
    let conversation = Rect {
        width: conversation_width.saturating_sub(scrollbar_gutter),
        ..area
    };
    (browser, Some(conversation))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 2,
        y: 3,
        width: 100,
        height: 30,
    };

    #[test]
    fn full_and_small_areas_give_the_browser_everything() {
        let mut divider = SideDivider::default();
        assert_eq!(divider.place(BrowserLayout::Full, AREA, 0), (AREA, None));
        let narrow = Rect { width: 60, ..AREA };
        assert_eq!(
            divider.place(BrowserLayout::Left, narrow, 0),
            (narrow, None)
        );
        let short = Rect { height: 8, ..AREA };
        assert_eq!(divider.place(BrowserLayout::Top, short, 0), (short, None));
        assert_eq!(
            divider.place(BrowserLayout::Bottom, short, 0),
            (short, None)
        );
        let empty = Rect { height: 0, ..AREA };
        for layout in [
            BrowserLayout::Top,
            BrowserLayout::Left,
            BrowserLayout::Right,
            BrowserLayout::Bottom,
        ] {
            assert_eq!(divider.place(layout, empty, 0), (empty, None));
        }
    }

    #[test]
    fn top_split_leaves_the_bottom_half_and_a_gap_row() {
        let (browser, conversation) = SideDivider::default().place(BrowserLayout::Top, AREA, 0);
        let conversation = conversation.unwrap();
        assert_eq!(browser, Rect::new(2, 3, 100, 15));
        assert_eq!(conversation, Rect::new(2, 19, 100, 14));
        assert_eq!(conversation.bottom(), AREA.bottom());
    }

    #[test]
    fn bottom_split_leaves_the_conversation_above_the_gap() {
        let (browser, conversation) = SideDivider::default().place(BrowserLayout::Bottom, AREA, 2);
        assert_eq!(conversation, Some(Rect::new(2, 3, 100, 14)));
        assert_eq!(browser, Rect::new(2, 18, 100, 15));
    }

    #[test]
    fn side_splits_leave_a_gap_column_and_clear_the_gutter() {
        let mut divider = SideDivider::default();
        let (browser, conversation) = divider.place(BrowserLayout::Left, AREA, 2);
        assert_eq!(browser, Rect::new(2, 3, 50, 30));
        assert_eq!(conversation.unwrap(), Rect::new(53, 3, 49, 30));
        let (browser, conversation) = divider.place(BrowserLayout::Right, AREA, 2);
        let conversation = conversation.unwrap();
        assert_eq!(browser, Rect::new(52, 3, 50, 30));
        assert_eq!(conversation, Rect::new(2, 3, 47, 30));
        assert!(conversation.right() + 2 < browser.x);
    }

    #[test]
    fn next_cycles_through_every_layout() {
        let mut layout = BrowserLayout::Full;
        let mut seen = Vec::new();
        for _ in 0..5 {
            layout = layout.next();
            seen.push(layout);
        }
        use BrowserLayout::*;
        assert_eq!(seen, [Top, Left, Right, Bottom, Full]);
    }

    #[test]
    fn dragging_mirrors_the_files_share_and_resizing_keeps_it_between_limits() {
        let mut divider = SideDivider::default();
        for (side, wider_edge, narrower_edge) in [
            (BrowserLayout::Left, 150, 0),
            (BrowserLayout::Right, 0, 150),
        ] {
            for (edge, expected_width) in [(wider_edge, 65), (narrower_edge, 35)] {
                divider.place(side, AREA, 2);
                let start = (divider.area.x, AREA.y).into();
                assert!(divider.handle_mouse(side, MouseEventKind::Down(MouseButton::Left), start));
                let end = (edge, AREA.bottom() + 3).into();
                assert!(divider.handle_mouse(side, MouseEventKind::Drag(MouseButton::Left), end));
                assert!(divider.handle_mouse(side, MouseEventKind::Up(MouseButton::Left), end));
                assert!(!divider.dragging);
                assert_eq!(divider.place(side, AREA, 2).0.width, expected_width);
                let wide = Rect { width: 200, ..AREA };
                assert_eq!(divider.place(side, wide, 2).0.width, expected_width * 2);
            }
            let narrow = Rect { width: 79, ..AREA };
            assert_eq!(divider.place(side, narrow, 2), (narrow, None));
            assert!(divider.area.is_empty());
        }
    }
}
