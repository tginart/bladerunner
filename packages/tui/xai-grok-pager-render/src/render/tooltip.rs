//! Purpose: Draw a passive text box beside a terminal control.
//! Input: A control rectangle, styled text, and the bounds of its pane.
//! Output: The cells that the box covers. The box never owns input or focus.
//!
//! Use `Tooltip::new(anchor, text).render(buf, bounds, theme)` for an explicit
//! event. For hover, call `hover.on_hover(anchor, || text)` on each frame.
//! Build the text only after the pointer stays on the control for 300 ms.

use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Clear, Padding, Widget};

use super::line_utils::truncate_line;
use super::wrapping::word_wrap_lines;
use crate::theme::Theme;

const HOVER_DELAY: Duration = Duration::from_millis(300);
const HORIZONTAL_INSET: u16 = 4;
const VERTICAL_INSET: u16 = 2;

/// Purpose: Keep the text and placement independent of the trigger.
/// Input: A control in screen cells and the text to display.
/// Output: A box below or above the control, or beside a vertical rail.
pub struct Tooltip<'a> {
    anchor: Rect,
    text: Text<'a>,
    max_width: u16,
    max_rows: u16,
    left: bool,
}

impl<'a> Tooltip<'a> {
    pub fn new(anchor: Rect, text: impl Into<Text<'a>>) -> Self {
        Self {
            anchor,
            text: text.into(),
            max_width: 54,
            max_rows: 6,
            left: false,
        }
    }

    pub fn max_size(mut self, columns: u16, rows: u16) -> Self {
        self.max_width = columns;
        self.max_rows = rows;
        self
    }

    pub fn left_of_anchor(mut self) -> Self {
        self.left = true;
        self
    }

    /// Purpose: Fit the box to the visible part of the pane.
    /// Input: The frame buffer, pane bounds, and current theme.
    /// Output: The box rectangle, or None if no text fits.
    pub fn render(self, buf: &mut Buffer, bounds: Rect, theme: &Theme) -> Option<Rect> {
        let bounds = bounds.intersection(buf.area);
        let anchor = self.anchor.intersection(bounds);
        if anchor.is_empty() {
            return None;
        }
        let above = anchor.top() - bounds.top();
        let below = bounds.bottom() - anchor.bottom();
        let (width, height) = if self.left {
            ((anchor.x - bounds.x).saturating_sub(1), bounds.height)
        } else {
            (bounds.width, above.max(below))
        };
        let columns = self.max_width.min(width.saturating_sub(HORIZONTAL_INSET));
        let rows = self.max_rows.min(height.saturating_sub(VERTICAL_INSET));
        if columns < 2 || rows == 0 {
            return None;
        }

        let lines = self.wrap(columns, rows);
        let text_width = lines
            .iter()
            .map(|line| line.width())
            .max()?
            .min(columns.into());
        if text_width == 0 {
            return None;
        }
        let width = text_width as u16 + HORIZONTAL_INSET;
        let height = lines.len() as u16 + VERTICAL_INSET;
        let (x, y) = if self.left {
            let y = anchor.y.saturating_sub(height / 2);
            (
                anchor.x - width - 1,
                y.clamp(bounds.y, bounds.bottom() - height),
            )
        } else {
            let y = if height <= below {
                anchor.bottom()
            } else {
                anchor.y - height
            };
            (anchor.x.min(bounds.right() - width), y)
        };
        let area = Rect::new(x, y, width, height);
        paint(buf, area, lines, theme);
        Some(area)
    }

    /// Purpose: Preserve span styles and mark overflow on the final visible row.
    /// Input: The available text columns and rows inside the border.
    /// Output: At most the requested number of rows.
    fn wrap(&self, columns: u16, rows: u16) -> Vec<Line<'static>> {
        let mut lines = word_wrap_lines(
            self.text.lines.iter().take(usize::from(rows) + 1),
            usize::from(columns),
        );
        if lines.len() > usize::from(rows) {
            lines.truncate(usize::from(rows));
            if let Some(last) = lines.last_mut() {
                last.push_span("…");
            }
        }
        lines
    }
}

/// Purpose: Replace the cells under the box without a change to the pane layout.
/// Input: The final area, wrapped rows, and active theme.
/// Output: An opaque rectangle with a one-cell border and horizontal padding.
fn paint(buf: &mut Buffer, area: Rect, lines: Vec<Line<'static>>, theme: &Theme) {
    let block = Block::bordered()
        .padding(Padding::horizontal(1))
        .style(
            Style::default()
                .bg(theme.bg_highlight)
                .fg(theme.text_primary),
        )
        .border_style(Style::default().fg(theme.gray_bright));
    let inner = block.inner(area);
    Clear.render(area, buf);
    block.render(area, buf);
    for (y, line) in (inner.y..inner.bottom()).zip(lines) {
        truncate_line(line, inner.width.into()).render(Rect::new(inner.x, y, inner.width, 1), buf);
    }
}

/// Purpose: Track one hover timer for the whole window.
/// Input: Only the control rectangles that the current frame exposes.
/// Output: A single deadline. Movement inside a control keeps its deadline.
#[derive(Default)]
pub struct TooltipHover {
    targets: Vec<Rect>,
    pointer: Option<Position>,
    target: Option<Rect>,
    deadline: Option<Instant>,
}

impl TooltipHover {
    pub fn begin_frame(&mut self) {
        self.targets.clear();
    }

    /// Check the current cells even when the tooltip timer is still active.
    pub fn is_hovered(&self, anchor: Rect) -> bool {
        self.pointer.is_some_and(|pos| anchor.contains(pos))
    }

    /// Purpose: Register a control and defer its text until the timer fires.
    /// Input: The same cell rectangle that the control uses for hit tests.
    /// Output: A tooltip only for the active control.
    pub fn on_hover<'a, T: Into<Text<'a>>>(
        &mut self,
        anchor: Rect,
        content: impl FnOnce() -> T,
    ) -> Option<Tooltip<'a>> {
        self.targets.push(anchor);
        (self.target == Some(anchor) && self.deadline.is_none())
            .then(|| Tooltip::new(anchor, content()))
    }

    /// Recheck the stationary pointer when a frame moves or removes a control.
    pub fn end_frame(&mut self, now: Instant) {
        self.update(self.pointer, now);
    }

    /// Purpose: Cancel the old timer as soon as the pointer leaves the control.
    /// Input: The new pointer, or None for a key, scroll, drag, or focus loss.
    /// Output: True when the caller must redraw the hover highlight or tooltip.
    pub fn update(&mut self, pointer: Option<Position>, now: Instant) -> bool {
        self.pointer = pointer;
        let target = pointer.and_then(|pos| {
            self.targets
                .iter()
                .rev()
                .find(|rect| rect.contains(pos))
                .copied()
        });
        if self.target == target {
            return false;
        }
        self.target = target;
        self.deadline = target.map(|_| now + HOVER_DELAY);
        true
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub fn reveal(&mut self, now: Instant) -> bool {
        if self.deadline.is_some_and(|at| now >= at) {
            self.deadline = None;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::{Color, Modifier};
    use ratatui::text::Span;

    #[test]
    fn explicit_tooltip_flips_and_clamps_in_an_offset_pane() {
        let bounds = Rect::new(14, 7, 24, 9);
        let mut buf = Buffer::empty(bounds);
        let anchor = Rect::new(36, 15, 2, 1);
        let area = Tooltip::new(anchor, "Pin chat")
            .render(&mut buf, bounds, &Theme::current())
            .unwrap();
        assert_eq!(area, Rect::new(26, 12, 12, 3));
        assert_eq!(buf[(26, 12)].symbol(), "┌");
        assert_eq!(buf[(37, 14)].symbol(), "┘");
        assert_eq!(buf[(36, 15)].symbol(), " ");
    }

    #[test]
    fn tooltip_wraps_styled_wide_text_and_marks_omitted_rows() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 14, 8));
        let bounds = buf.area;
        let anchor = Rect::new(1, 0, 2, 1);
        let style = Style::default()
            .fg(Color::Green)
            .add_modifier(Modifier::BOLD);
        let text = Line::from(Span::styled("中文 field details", style));
        let area = Tooltip::new(anchor, text)
            .max_size(6, 2)
            .render(&mut buf, bounds, &Theme::current())
            .unwrap();
        assert_eq!(area.top(), anchor.bottom());
        assert_eq!(area.height, 4);
        assert_eq!(buf[(3, 2)].symbol(), "中");
        assert_eq!(buf[(3, 2)].fg, Color::Green);
        assert!(buf[(3, 2)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(8, 3)].symbol(), "…");
    }

    #[test]
    fn tooltip_stays_left_of_the_rail_and_inside_the_buffer_after_resize() {
        let mut buf = Buffer::empty(Rect::new(5, 6, 20, 6));
        let bounds = Rect::new(4, 5, 90, 30);
        let anchor = Rect::new(21, 11, 2, 1);
        let area = Tooltip::new(anchor, "preview")
            .left_of_anchor()
            .render(&mut buf, bounds, &Theme::current())
            .unwrap();
        assert_eq!(area.right() + 1, anchor.x);
        assert_eq!(area.bottom(), buf.area.bottom());
    }

    #[test]
    fn empty_or_tiny_tooltip_does_not_erase_any_cells() {
        let bounds = Rect::new(0, 0, 14, 7);
        let mut buf = Buffer::empty(bounds);
        let before = buf.clone();
        let theme = Theme::current();
        for (anchor, text) in [
            (Rect::new(1, 1, 3, 1), ""),
            (Rect::new(1, 2, 3, 3), "no room"),
            (Rect::new(0, 10, 3, 1), "off screen"),
        ] {
            assert_eq!(
                Tooltip::new(anchor, text).render(&mut buf, bounds, &theme),
                None
            );
        }
        assert_eq!(buf, before);
    }

    #[test]
    fn hover_delays_content_once_per_target_and_cancels_on_leave() {
        let mut hover = TooltipHover::default();
        let first = Rect::new(0, 0, 4, 1);
        let second = Rect::new(4, 0, 2, 1);
        let start = Instant::now();
        let at = start + Duration::from_millis(300);
        assert!(
            hover
                .on_hover(first, || -> String { panic!("too early") })
                .is_none()
        );
        assert!(hover.on_hover(second, || "second").is_none());
        assert!(hover.update(Some((0, 0).into()), start));
        assert!(hover.is_hovered(first));
        assert!(!hover.update(Some((3, 0).into()), start + Duration::from_millis(200)));
        assert_eq!(hover.deadline(), Some(at));
        assert!(!hover.reveal(at - Duration::from_millis(1)));
        assert!(hover.reveal(at));
        assert_eq!(hover.deadline(), None);
        assert!(hover.on_hover(first, || "first").is_some());
        assert!(hover.update(Some((4, 0).into()), at));
        assert_eq!(hover.deadline(), Some(at + HOVER_DELAY));
        assert!(hover.update(None, at));
        assert!(!hover.is_hovered(second));
        assert!(!hover.reveal(at + HOVER_DELAY));
        assert!(hover.on_hover(second, || "second").is_none());
    }

    #[test]
    fn hover_discards_targets_absent_from_the_next_frame() {
        let mut hover = TooltipHover::default();
        let now = Instant::now();
        hover.update(Some((2, 0).into()), now);
        hover.begin_frame();
        hover.on_hover(Rect::new(0, 0, 4, 1), || "first");
        hover.end_frame(now);
        assert_eq!(hover.deadline(), Some(now + HOVER_DELAY));
        hover.begin_frame();
        hover.end_frame(now);
        assert_eq!(hover.deadline(), None);
    }
}
