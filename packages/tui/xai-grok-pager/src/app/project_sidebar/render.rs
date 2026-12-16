/*
Purpose: Draw the project list next to the full chat, or alone on small screens.
Input: The available cells, open agents and current sidebar state.
Output: The rectangle that remains for the active chat.
*/

use super::{AgentId, AgentView, Row, Sidebar, Status};
use crate::render::tooltip::{Tooltip, TooltipHover};
use crate::theme::Theme;
use crate::views::goal_detail::truncate_to_width;
use crate::views::session_title::sanitize_display_text;
use indexmap::IndexMap;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use std::path::Path;
use unicode_width::UnicodeWidthStr;

const MIN_SPLIT_WIDTH: u16 = 100;
const MIN_SIDEBAR_WIDTH: u16 = 24;
const MIN_CHAT_WIDTH: u16 = 64;

impl Sidebar {
    pub(in crate::app) fn reset_area(&mut self) {
        self.area = Rect::default();
        self.divider.clear();
        self.divider_pointer = None;
    }

    pub(in crate::app) fn focused(&self) -> bool {
        !self.area.is_empty() && self.focused
    }

    /*
    Purpose: Reserve space once for the entire conversation and composer.
    Input: The screen area and open agents in this window.
    Output: The chat bounds, or None for a full-screen picker.
    */
    pub(in crate::app) fn draw(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        agents: &IndexMap<AgentId, AgentView>,
        active: AgentId,
        tooltips: &mut TooltipHover,
    ) -> Option<Rect> {
        if !self.open || area.width < 12 || area.height < 5 {
            self.reset_area();
            return Some(area);
        }
        self.narrow = area.width < MIN_SPLIT_WIDTH;
        let width = if self.narrow {
            self.reset_area();
            self.focused = true;
            area.width
        } else {
            let default_width = (area.width / 4).clamp(32, 42);
            self.divider
                .place_sidebar(area, default_width, MIN_SIDEBAR_WIDTH, MIN_CHAT_WIDTH)
        };
        self.area = Rect { width, ..area };
        self.sync(agents, active);
        self.offset = self.offset.min(self.max_offset());
        let theme = Theme::current();
        let base = Style::default().bg(theme.bg_dark).fg(theme.text_primary);
        buf.set_style(self.area, base);
        let accent = if self.focused { theme.path } else { theme.gray };
        self.divider.render(buf, self.divider_pointer);
        let bold = base.add_modifier(Modifier::BOLD);
        buf.set_string(area.x + 1, area.y, "Chats", bold.fg(accent));
        buf.set_string(
            self.area.right() - 3,
            area.y,
            "×",
            base.fg(theme.gray_bright),
        );
        let mut tooltip = None;
        for (line, row) in self
            .rows
            .iter()
            .skip(self.offset)
            .take(self.height())
            .enumerate()
        {
            let y = area.y + 1 + line as u16;
            let selected = line + self.offset == self.selected;
            if let Some(tip) = self.draw_row(buf, row, y, selected, &theme, tooltips) {
                tooltip = Some(tip);
            }
        }
        let footer = if let Some(error) = &self.error {
            format!("Error: {}", sanitize_display_text(error))
        } else if self.busy {
            "Updating…".into()
        } else if self.focused {
            "p pin  h hide  r refresh".into()
        } else {
            "F6 focus   /projects close".into()
        };
        let hints = if self.focused {
            "↑↓ move  Enter open  q close"
        } else {
            "! needs input  ✓ finished"
        };
        let dim = base.fg(theme.gray_bright);
        let len = usize::from(width - 2);
        buf.set_stringn(area.x + 1, area.bottom() - 2, footer, len, dim);
        buf.set_stringn(area.x + 1, area.bottom() - 1, hints, len, dim);
        if let Some(tip) = tooltip {
            // Leave a clear column beside the resize handle.
            let bounds = Rect {
                width: width - 2,
                ..self.area
            };
            tip.render(buf, bounds, &theme);
        }
        (!self.narrow).then_some(Rect {
            x: area.x + width,
            width: area.width - width,
            ..area
        })
    }

    /*
    Purpose: Keep action columns fixed when titles contain wide characters.
    Input: A single row and its screen position.
    Output: A styled row with a status mark and applicable controls.
    */
    fn draw_row(
        &self,
        buf: &mut Buffer,
        row: &Row,
        y: u16,
        selected: bool,
        theme: &Theme,
        tooltips: &mut TooltipHover,
    ) -> Option<Tooltip<'static>> {
        let mut tooltip = None;
        let x = self.area.x;
        let right = self.area.right();
        let prefs = &self.history.prefs;
        let current = matches!(row, Row::Thread(t) if t.agent == self.active);
        let mut style = Style::default().fg(theme.text_primary);
        if selected && self.focused {
            style = style.bg(theme.bg_highlight).add_modifier(Modifier::BOLD);
        } else if current {
            style = style.bg(theme.bg_light).fg(theme.accent_user);
        }
        buf.set_style(Rect::new(x, y, self.area.width - 1, 1), style);
        if current {
            buf.set_string(x, y, "▌", style.fg(theme.accent_user));
        }
        let mut pin = None;
        let mut end = right - 1;
        let (start, label) = match row {
            Row::Heading(label) => {
                style = style.fg(theme.gray_bright).add_modifier(Modifier::BOLD);
                (x + 1, label.to_string())
            }
            Row::Project(root, status) => {
                let closed = self.collapsed.contains(root);
                let marker = if closed { "▸" } else { "▾" };
                style = style.add_modifier(Modifier::BOLD);
                buf.set_string(x + 1, y, marker, style.fg(theme.path));
                buf.set_string(right - 6, y, "−", style.fg(theme.gray));
                if closed {
                    let (symbol, color) = badge(*status, theme);
                    buf.set_string(right - 8, y, symbol, style.fg(color));
                }
                tooltip = tooltips.on_hover(
                    Rect::new(right - 7, y, 3, 1),
                    || "Hide project\nRestore it from Hidden.",
                );
                pin = Some(prefs.projects.contains(root));
                end = right - 8;
                (x + 3, name(root))
            }
            Row::Thread(t) => {
                let status = if current && !self.narrow && t.status == Status::Finished {
                    Status::Idle
                } else {
                    t.status
                };
                let (symbol, color) = badge(status, theme);
                buf.set_string(x + 2, y, symbol, style.fg(color));
                pin = t.id.as_ref().map(|id| prefs.threads.contains(id));
                end = right - 4;
                if pin == Some(true) && self.area.width >= 24 {
                    let budget = ((self.area.width - 8) / 3).min(12);
                    let project = truncate_to_width(&name(&t.root), usize::from(budget));
                    end -= budget + 1;
                    buf.set_string(end + 1, y, project, style.fg(theme.gray_bright));
                }
                (x + 4, t.title.clone())
            }
            Row::More(_, count) => {
                style = style.fg(theme.gray_bright);
                (x + 4, format!("Show {count} more"))
            }
            Row::Hidden => {
                let arrow = if self.show_hidden { "▾" } else { "▸" };
                (x + 1, format!("{arrow} Hidden ({})", prefs.hidden.len()))
            }
            Row::Restore(root) => (x + 3, format!("+ Restore {}", name(root))),
        };
        if let Some(pinned) = pin {
            let (icon, color) = if pinned {
                ("★", theme.warning)
            } else {
                ("☆", theme.gray)
            };
            buf.set_string(right - 3, y, icon, style.fg(color));
            let target = Rect::new(right - 4, y, 3, 1);
            let tip = tooltips.on_hover(target, || match (row, pinned) {
                (Row::Project(..), false) => "Pin project above others",
                (Row::Project(..), true) => "Unpin project",
                (_, false) => "Pin chat above projects",
                (_, true) => "Unpin chat",
            });
            tooltip = tooltip.or(tip);
        }
        let budget = usize::from(end - start);
        buf.set_stringn(start, y, truncate_to_width(&label, budget), budget, style);
        if label.width() > budget && matches!(row, Row::Thread(_) | Row::Project(..)) {
            let target = Rect::new(start, y, end - start, 1);
            tooltip = tooltip.or(tooltips.on_hover(target, || label));
        }
        tooltip
    }
}

fn name(path: &Path) -> String {
    let label = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    sanitize_display_text(&label).into_owned()
}

fn badge(status: Status, theme: &Theme) -> (&'static str, Color) {
    match status {
        Status::Idle => (" ", theme.gray),
        Status::Working => ("●", theme.running),
        Status::Finished => ("✓", theme.accent_success),
        Status::NeedsInput => ("!", theme.warning),
    }
}
