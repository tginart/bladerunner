/*
Purpose: Show the file browser positions around a central Full option.
Input: The Layout button, the browser bounds, and the pointer position.
Output: A popup with the same rectangles for paint and mouse input.
*/

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Borders, Clear, Widget};

use super::BrowserLayout;
use crate::theme::Theme;

/// The popup touches the Layout button so the pointer can cross directly into it.
#[derive(Clone, Copy)]
pub(super) struct LayoutPicker {
    pub(super) area: Rect,
}

impl LayoutPicker {
    // Two border cells, two seven-cell sides, and four cells for Full.
    pub(super) const MIN_WIDTH: u16 = 20;

    pub(super) fn above(button: Rect, bounds: Rect) -> Self {
        let width = 25.min(bounds.width);
        let height = if button.y - bounds.y >= 5 { 5 } else { 3 };
        let center = button.x + button.width / 2;
        let x = center
            .saturating_sub(width / 2)
            .clamp(bounds.x, bounds.right() - width);
        Self {
            area: Rect::new(x, button.y - height, width, height),
        }
    }

    pub(super) fn choice_at(self, point: Position) -> Option<BrowserLayout> {
        self.choices()
            .into_iter()
            .find_map(|(layout, _, rect)| rect.contains(point).then_some(layout))
    }

    /*
    Purpose: Draw the current position and highlight the choice under the pointer.
    Input: The buffer, theme, current layout, and pointer cell.
    Output: The popup above the Layout button.
    */
    pub(super) fn render(
        self,
        buf: &mut Buffer,
        theme: &Theme,
        current: BrowserLayout,
        pointer: Option<(u16, u16)>,
    ) {
        let borders = if self.area.height == 5 {
            Borders::ALL
        } else {
            Borders::LEFT | Borders::RIGHT
        };
        Clear.render(self.area, buf);
        Block::default()
            .borders(borders)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.gray_dim))
            .style(Style::default().bg(theme.bg_light))
            .render(self.area, buf);
        for (layout, label, rect) in self.choices() {
            let mut style = Style::default().fg(theme.command);
            if layout == current {
                style = style.fg(theme.text_primary).add_modifier(Modifier::BOLD);
            }
            if pointer.is_some_and(|point| rect.contains(point.into())) {
                style = style
                    .fg(theme.text_primary)
                    .bg(theme.bg_hover)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
            }
            buf.set_style(rect, style);
            Line::from(label).centered().render(rect, buf);
        }
    }

    /// The top and bottom rows each select one direction. The middle row has three targets.
    fn choices(self) -> [(BrowserLayout, &'static str, Rect); 5] {
        use BrowserLayout::*;
        let x = self.area.x + 1;
        let y = self.area.y + self.area.height / 2;
        let width = self.area.width - 2;
        let side = 7;
        [
            (Top, "↑ Top", Rect::new(x, y - 1, width, 1)),
            (Left, "← Left", Rect::new(x, y, side, 1)),
            (Full, "Full", Rect::new(x + side, y, width - 2 * side, 1)),
            (Right, "Right →", Rect::new(x + width - side, y, side, 1)),
            (Bottom, "↓ Bottom", Rect::new(x, y + 1, width, 1)),
        ]
    }
}
