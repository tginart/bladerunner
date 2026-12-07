/*
Purpose: Show the file browser positions around a central Full option.
Input: The Layout button, the browser bounds, and the pointer position.
Output: A popup with the same rectangles for paint and mouse input.
*/

use crossterm::event::{MouseButton, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Borders, Clear, Widget};

use super::BrowserLayout;
use crate::theme::Theme;

/// Shared controls at the bottom right of the Files and pull request panes.
#[derive(Default)]
pub(crate) struct PaneFooter {
    pub(crate) close: Rect,
    pub(super) layout: Rect,
    pub(super) picker: Option<LayoutPicker>,
}

pub(crate) enum PickerAction {
    Pass,
    Handled,
    Select(BrowserLayout),
}

impl PaneFooter {
    pub(crate) fn dismiss_picker(&mut self) {
        self.picker = None;
    }

    pub(crate) fn over_picker(&self, point: Position) -> bool {
        self.picker
            .is_some_and(|picker| picker.area.contains(point))
    }

    /// Purpose: Keep the popup visible as the pointer crosses from Layout into it.
    /// Input: The pointer event and pane bounds. Output: An optional layout choice.
    pub(crate) fn mouse(
        &mut self,
        kind: MouseEventKind,
        point: Position,
        bounds: Rect,
    ) -> PickerAction {
        let click = kind == MouseEventKind::Down(MouseButton::Left);
        if let Some(picker) = self.picker
            && picker.area.contains(point)
        {
            if click && let Some(layout) = picker.choice_at(point) {
                self.dismiss_picker();
                return PickerAction::Select(layout);
            }
            return PickerAction::Handled;
        }
        if click || kind == MouseEventKind::Moved {
            self.picker = self
                .layout
                .contains(point)
                .then(|| LayoutPicker::above(self.layout, bounds));
            if self.picker.is_some() {
                return PickerAction::Handled;
            }
        }
        PickerAction::Pass
    }

    /// Purpose: Draw Layout and Close at the same positions in every workspace pane.
    /// Input: The pane bounds and pointer. Output: The right boundary for other actions.
    pub(crate) fn render(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        layout: BrowserLayout,
        pointer: Option<(u16, u16)>,
        theme: &Theme,
    ) -> u16 {
        self.close = Rect::default();
        self.layout = Rect::default();
        let mut right = area.right();
        if area.height < 4 {
            self.dismiss_picker();
            return right;
        }
        let y = area.bottom() - 1;
        let close = "[Close]";
        if area.width >= close.len() as u16 {
            self.close = Rect::new(right - close.len() as u16, y, close.len() as u16, 1);
            buf.set_string(
                self.close.x,
                y,
                close,
                button_style(self.close, pointer, theme),
            );
            right = self.close.x.saturating_sub(2);
        }
        if area.width >= LayoutPicker::MIN_WIDTH {
            let full = format!("[Layout: {}]", layout.label());
            let label = if full.len() <= usize::from(right - area.x) {
                &full
            } else {
                "[Layout]"
            };
            self.layout = Rect::new(right - label.len() as u16, y, label.len() as u16, 1);
            buf.set_string(
                self.layout.x,
                y,
                label,
                button_style(self.layout, pointer, theme),
            );
            right = self.layout.x.saturating_sub(2);
        }
        if let Some(picker) = self.picker {
            picker.render(buf, theme, layout, pointer);
        }
        right
    }
}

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

/// The style of a footer button: underlined and bright under the pointer.
pub(crate) fn button_style(rect: Rect, pointer: Option<(u16, u16)>, theme: &Theme) -> Style {
    let style = Style::default().fg(theme.command);
    match pointer {
        Some(point) if rect.contains(point.into()) => style
            .fg(theme.text_primary)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        _ => style,
    }
}
