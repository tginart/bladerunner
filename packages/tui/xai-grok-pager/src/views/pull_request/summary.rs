//! Purpose: Restore a minimized PR pane from a chip on the session transcript.
//! Input: The session snapshot and available area. Output: A clickable PR badge.

use super::Viewer;
use crate::theme::Theme;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::Style,
    widgets::{Clear, Widget},
};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Display {
    #[default]
    Column,
    Chip,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Open,
    Minimize,
    Close,
    Refresh,
}

#[derive(Default)]
pub struct Summary {
    pub display: Display,
    area: Rect,
}

impl Summary {
    pub fn button_at(&self, pos: (u16, u16)) -> Option<Rect> {
        self.area.contains(pos.into()).then_some(self.area)
    }

    pub fn clear_hits(&mut self) {
        self.area = Rect::default();
    }

    pub fn mouse(&self, mouse: &MouseEvent) -> Option<Option<Control>> {
        self.button_at((mouse.column, mouse.row))?;
        Some((mouse.kind == MouseEventKind::Down(MouseButton::Left)).then_some(Control::Open))
    }
}

impl Viewer {
    pub fn draw_summary(&mut self, buf: &mut Buffer, bounds: Rect, theme: &Theme) -> Option<Rect> {
        if self.summary.display != Display::Chip || bounds.is_empty() {
            return None;
        }
        let badge = self.data.as_ref().map_or("Pull request", |pr| &pr.badge);
        let label = format!(" {badge} [+] ");
        let width = label.width().min(usize::from(bounds.width)) as u16;
        let area = Rect::new(bounds.right() - width, bounds.y, width, 1);
        self.summary.area = area;
        Clear.render(area, buf);
        buf.set_stringn(
            area.x,
            area.y,
            label,
            usize::from(width),
            Style::default().fg(theme.accent_user).bg(theme.bg_dark),
        );
        Some(area)
    }
}
