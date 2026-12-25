/*
Purpose: Draw the project list next to the full chat, or alone on small screens.
Input: The available cells, open agents and current sidebar state.
Output: The rectangle that remains for the active chat.
*/

use super::input::{HIDE, Intent, NEW, PIN, Target};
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
        self.pointer = None;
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
        page_size: u16,
        tooltips: &mut TooltipHover,
    ) -> Option<Rect> {
        if !self.open || area.width < 12 || area.height < 5 {
            self.reset_area();
            return Some(area);
        }
        let layout_changed = self.area.height != area.height || self.page_size != page_size;
        self.page_size = page_size;
        self.narrow = area.width < MIN_SPLIT_WIDTH;
        let width = if self.narrow {
            self.divider.clear();
            self.focused = true;
            area.width
        } else {
            let default_width = (area.width / 4).clamp(32, 42);
            self.divider
                .place_sidebar(area, default_width, MIN_SIDEBAR_WIDTH, MIN_CHAT_WIDTH)
        };
        self.area = Rect { width, ..area };
        self.sync(agents, active, layout_changed);
        self.offset = self.offset.min(self.max_offset());
        let theme = Theme::current();
        let base = Style::default().bg(theme.bg_dark).fg(theme.text_primary);
        buf.set_style(self.area, base);
        let accent = if self.focused { theme.path } else { theme.gray };
        self.divider.render(buf, self.pointer);
        let bold = base.add_modifier(Modifier::BOLD);
        let hover = self.target();
        buf.set_stringn(
            area.x + 1,
            area.y,
            "Chats",
            usize::from(width - 8),
            bold.fg(accent),
        );
        let mut tooltip = None;
        for (column, icon, target) in [(HIDE, "↻", Target::Refresh), (PIN, "×", Target::Close)] {
            let rect = self.button_rect(column, area.y);
            let style = button_style(base.fg(theme.gray_bright), hover == Some(target), &theme);
            buf.set_string(rect.x, rect.y, format!(" {icon} "), style);
            tooltip = tooltip.or(tooltips.on_hover(rect, || self.hover_hint(target)));
        }
        let end = (self.offset + self.height()).min(self.rows.len());
        for index in self.offset..end {
            let intent = match hover {
                Some(Target::Row(i, intent)) if i == index => Some(intent),
                _ => None,
            };
            if let Some(tip) = self.draw_row(buf, index, intent, &theme, tooltips) {
                tooltip = Some(tip);
            }
        }
        let hints = match hover {
            Some(target) => self.hover_hint(target),
            None if self.focused && width < 30 => "↑↓ move  Enter open",
            None if self.focused => "↑↓ move  Enter open  q close",
            None if width < 28 => "ᶻᶻ closed ! ask ✓ done",
            None => "ᶻᶻ closed  ! input  ✓ done",
        };
        let dim = base.fg(theme.gray_bright);
        let len = usize::from(width - 2);
        let hint_style = if hover.is_some() {
            dim.fg(theme.path)
        } else {
            dim
        };
        for (rect, target, label) in self.footer_buttons() {
            let style = button_style(dim, hover == Some(target), &theme);
            buf.set_string(rect.x, rect.y, label, style);
            tooltip = tooltip.or(tooltips.on_hover(rect, || self.button_help(target)));
        }
        let status = if let Some(error) = &self.error {
            sanitize_display_text(error)
        } else if self.busy {
            "Updating…".into()
        } else {
            hints.into()
        };
        buf.set_stringn(area.x + 1, area.bottom() - 1, status, len, hint_style);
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
    Purpose: Share the footer layout between paint and input.
    Input: The available width, focus and keyboard selection.
    Output: Complete labels with a hit area for each available action.
    */
    pub(super) fn footer_buttons(&self) -> Vec<(Rect, Target, &'static str)> {
        let mut buttons = Vec::new();
        let mut x = self.area.x + 1;
        let compact = self.area.width < 31;
        let mut add = |target, label: &'static str| {
            let width = label.chars().count() as u16;
            if x + width < self.area.right() {
                buttons.push((
                    Rect::new(x, self.area.bottom() - 2, width, 1),
                    target,
                    label,
                ));
                x += width + 1;
            }
        };
        if !self.focused {
            add(Target::Focus, "F6 focus");
            add(Target::Close, "× close");
            return buttons;
        }
        let row = |intent| Target::Row(self.selected, intent);
        let prefs = &self.history.prefs;
        let (root, pinned) = match self.rows.get(self.selected) {
            Some(Row::Project(root, _)) => (root, Some(prefs.projects.contains(root))),
            Some(Row::Thread(t)) => (&t.root, t.id.as_ref().map(|id| prefs.threads.contains(id))),
            Some(Row::Hidden(_)) => {
                add(
                    row(Intent::Open),
                    if self.show_hidden {
                        "Enter collapse"
                    } else {
                        "Enter expand"
                    },
                );
                return buttons;
            }
            Some(Row::Restore(_) | Row::RestoreThread(_)) => {
                add(row(Intent::Open), "Enter restore");
                return buttons;
            }
            _ => return buttons,
        };
        add(row(Intent::New), "n new");
        if !prefs.hidden.contains(root) {
            let closed = self.collapsed.contains(root);
            let label = match (closed, compact) {
                (true, true) => "c ▸",
                (false, true) => "c ▾",
                (true, false) => "c expand",
                (false, false) => "c collapse",
            };
            add(row(Intent::Collapse), label);
        }
        if let Some(pinned) = pinned {
            let label = match (pinned, self.area.width < 33) {
                (true, true) => "p ★",
                (true, false) => "p unpin",
                (false, _) => "p pin",
            };
            add(row(Intent::Pin), label);
            add(row(Intent::Hide), "h hide");
        }
        buttons
    }

    /*
    Purpose: Explain the exact action before a click.
    Input: The control under the mouse.
    Output: A short description for the footer.
    */
    fn hover_hint(&self, target: Target) -> &'static str {
        let prefs = &self.history.prefs;
        let (index, intent) = match target {
            Target::Close => return "Close sidebar (q)",
            Target::Refresh => return "Refresh history (r)",
            Target::Focus => return "Focus sidebar (F6)",
            Target::Resize => return "Drag to resize",
            Target::Row(index, intent) => (index, intent),
        };
        match (&self.rows[index], intent) {
            (_, Intent::New) => "New chat in project (n or +)",
            (Row::Thread(t), Intent::Collapse) if self.collapsed.contains(&t.root) => {
                "Expand project (c)"
            }
            (Row::Thread(_), Intent::Collapse) => "Collapse project (c)",
            (Row::Project(..), Intent::Hide) => "Hide project (h)",
            (_, Intent::Hide) => "Hide chat (h)",
            (Row::Project(root, _), Intent::Pin) if prefs.projects.contains(root) => {
                "Unpin project (p)"
            }
            (Row::Project(..), Intent::Pin) => "Pin project (p)",
            (Row::Thread(t), Intent::Pin)
                if t.id.as_ref().is_some_and(|id| prefs.threads.contains(id)) =>
            {
                "Unpin chat (p)"
            }
            (_, Intent::Pin) => "Pin chat (p)",
            (_, Intent::Page(n)) if n < 0 => "Previous chats (PgUp)",
            (_, Intent::Page(_)) => "More chats (PgDn)",
            (Row::Project(root, _), _) if self.collapsed.contains(root) => "Expand project (c)",
            (Row::Project(..), _) => "Collapse project (c)",
            (Row::Restore(_), _) => "Restore project (Enter)",
            (Row::RestoreThread(_), _) => "Restore chat (Enter)",
            (Row::Hidden(_), _) if self.show_hidden => "Collapse hidden items",
            (Row::Hidden(_), _) => "Show hidden items",
            (Row::Thread(t), _)
                if self
                    .windows
                    .get(&t.root)
                    .is_some_and(|w| w.rows.contains(&index)) =>
            {
                "Open chat · Scroll for more"
            }
            (Row::Thread(t), _) if t.agent.is_some() => "Switch to open chat (Enter)",
            _ => "Open chat (Enter)",
        }
    }

    /*
    Purpose: Explain where a chat or project goes after a click.
    Input: A row button or a shortcut in the footer.
    Output: Extra detail for the tooltip, or the same hint as the status line.
    */
    fn button_help(&self, target: Target) -> &'static str {
        match target {
            Target::Row(i, Intent::Hide) if matches!(self.rows[i], Row::Project(..)) => {
                "Hide project\nRestore it from Hidden."
            }
            Target::Row(_, Intent::Hide) => "Hide chat\nRestore it from Hidden.",
            Target::Row(i, Intent::Pin) => match &self.rows[i] {
                Row::Project(root, _) if !self.history.prefs.projects.contains(root) => {
                    "Pin project above others"
                }
                Row::Thread(t)
                    if t.id
                        .as_ref()
                        .is_some_and(|id| !self.history.prefs.threads.contains(id)) =>
                {
                    "Pin chat above projects"
                }
                _ => self.hover_hint(target),
            },
            _ => self.hover_hint(target),
        }
    }

    /*
    Purpose: Keep action columns fixed when titles contain wide characters.
    Input: A single row and its screen position.
    Output: A styled row with a status mark and applicable controls.
    */
    fn draw_row(
        &self,
        buf: &mut Buffer,
        index: usize,
        hover: Option<Intent>,
        theme: &Theme,
        tooltips: &mut TooltipHover,
    ) -> Option<Tooltip<'static>> {
        let mut tooltip = None;
        let row = &self.rows[index];
        let y = self.area.y + 1 + (index - self.offset) as u16;
        let help = |intent| self.button_help(Target::Row(index, intent));
        let x = self.area.x;
        let right = self.area.right();
        let prefs = &self.history.prefs;
        let current = matches!(row, Row::Thread(t) if t.agent == self.active);
        let mut style = Style::default().fg(theme.text_primary);
        if hover.is_some() {
            style = style.bg(theme.bg_hover).fg(theme.text_primary);
        } else if index == self.selected && self.focused {
            style = style.bg(theme.bg_highlight).add_modifier(Modifier::BOLD);
        } else if current {
            style = style.bg(theme.bg_light).fg(theme.accent_user);
        }
        buf.set_style(Rect::new(x, y, self.area.width - 1, 1), style);
        if current {
            buf.set_string(x, y, "▌", style.fg(theme.accent_user));
        } else if index == self.selected && self.focused {
            buf.set_string(x, y, "▏", style.fg(theme.path));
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
                tooltip = tooltips.on_hover(Rect::new(x + 1, y, 1, 1), || help(Intent::Collapse));
                let new_style =
                    button_style(style.fg(theme.path), hover == Some(Intent::New), theme);
                let new = self.button_rect(NEW, y);
                buf.set_string(new.x, y, " + ", new_style);
                tooltip = tooltip.or(tooltips.on_hover(new, || help(Intent::New)));
                end = new.x;
                if closed && self.area.width >= 18 {
                    end -= 2;
                    let (symbol, color) = badge(*status, theme);
                    buf.set_string(end, y, symbol, style.fg(color));
                } else if let Some(w) = self.windows.get(root)
                    && !w.rows.is_empty()
                {
                    let range = format!(
                        "{}–{}/{}",
                        w.offset + 1,
                        w.offset + w.rows.len(),
                        w.indices.len()
                    );
                    let cells = range.chars().count() as u16;
                    if end - x >= cells + 10 {
                        end -= cells + 1;
                        buf.set_string(end + 1, y, range, style.fg(theme.gray_bright));
                    }
                }
                pin = Some(prefs.projects.contains(root));
                (x + 3, name(root))
            }
            Row::Thread(t) => {
                let mut badge_x = x + 1;
                for (column, delta) in self.page_arrows(index).into_iter().flatten() {
                    let arrow = if delta < 0 { "↑" } else { "↓" };
                    let arrow_style = button_style(
                        style.fg(theme.path),
                        hover == Some(Intent::Page(delta)),
                        theme,
                    );
                    buf.set_string(column, y, arrow, arrow_style);
                    badge_x = column + 1;
                    tooltip = tooltip
                        .or(tooltips
                            .on_hover(Rect::new(column, y, 1, 1), || help(Intent::Page(delta))));
                }
                let start = x + 4;
                if t.agent.is_none() {
                    // A one-row page can have both arrows in the status column.
                    let marker = if start - badge_x == 1 {
                        "ᶻ"
                    } else {
                        "ᶻᶻ"
                    };
                    buf.set_string(badge_x, y, marker, style.fg(theme.gray_bright));
                    let rect = Rect::new(badge_x, y, marker.width() as u16, 1);
                    tooltip = tooltip.or(tooltips.on_hover(rect, || {
                        "Not open in this window.\nOnce open, it stays open when you switch chats."
                    }));
                } else if !current || self.narrow || t.status != Status::Finished {
                    let (symbol, color) = badge(t.status, theme);
                    buf.set_string(badge_x.max(x + 2), y, symbol, style.fg(color));
                }
                pin = t.id.as_ref().map(|id| prefs.threads.contains(id));
                if pin.is_some() {
                    end = self.button_rect(HIDE, y).x;
                }
                if pin == Some(true) && self.area.width >= 24 {
                    let budget = ((self.area.width - 12) / 3).min(12);
                    let project = name(&t.root);
                    end -= budget + 1;
                    let label = truncate_to_width(&project, usize::from(budget));
                    buf.set_string(end + 1, y, label, style.fg(theme.gray_bright));
                    if project.width() > usize::from(budget) {
                        let rect = Rect::new(end + 1, y, budget, 1);
                        tooltip = tooltip.or(tooltips.on_hover(rect, || project));
                    }
                }
                (start, t.title.clone())
            }
            Row::Hidden(count) => {
                let arrow = if self.show_hidden { "▾" } else { "▸" };
                (x + 1, format!("{arrow} Hidden ({count})"))
            }
            Row::Restore(root) => (x + 3, format!("+ Restore {}", name(root))),
            Row::RestoreThread(t) => (x + 3, format!("+ {} · {}", t.title, name(&t.root))),
        };
        if let Some(pinned) = pin {
            let (icon, color) = if pinned {
                ("★", theme.warning)
            } else {
                ("☆", theme.gray)
            };
            for (column, glyph, intent, fg) in [
                (HIDE, "−", Intent::Hide, theme.gray),
                (PIN, icon, Intent::Pin, color),
            ] {
                let rect = self.button_rect(column, y);
                let button = button_style(style.fg(fg), hover == Some(intent), theme);
                buf.set_string(rect.x, y, format!(" {glyph} "), button);
                tooltip = tooltip.or(tooltips.on_hover(rect, || help(intent)));
            }
        }
        let width = end.saturating_sub(start);
        let budget = usize::from(width);
        buf.set_stringn(start, y, truncate_to_width(&label, budget), budget, style);
        if width > 0 && label.width() > budget && !matches!(row, Row::Heading(_)) {
            let target = Rect::new(start, y, width, 1);
            tooltip = tooltip.or(tooltips.on_hover(target, || label));
        }
        tooltip
    }
}

fn button_style(style: Style, hovered: bool, theme: &Theme) -> Style {
    if hovered {
        style
            .bg(theme.path)
            .fg(theme.bg_dark)
            .add_modifier(Modifier::BOLD)
    } else {
        style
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
