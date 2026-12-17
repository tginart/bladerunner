//! Purpose: Composite desktop surfaces and build matching pointer hit areas.

use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget};
use unicode_width::UnicodeWidthStr;
use uuid::Uuid;

use super::dock_animation::{Direction, DockAnimation};
use super::geometry::{Drag, DragKind};
use super::{Desktop, Directory, Dock, Edit, Hit, Surface, Window};
use crate::theme::Theme;

pub(super) const AVATARS: [&str; 4] = ["◈", "◆", "✦", "●"];
pub(super) const CORNERS: [&str; 4] = ["Top left", "Top right", "Bottom right", "Bottom left"];

/// A frame and its hit map share cell coordinates and paint order.
struct Paint<'a> {
    buf: &'a mut Buffer,
    hits: &'a mut Vec<(Rect, Hit)>,
    pointer: Option<Position>,
    drag: Option<Drag>,
    avatar: Rect,
    theme: Theme,
}

impl Paint<'_> {
    // The avatar sits above the title bar of top- and right-snapped windows.
    fn title_width(&self, title: Rect) -> u16 {
        if title.intersects(self.avatar) && self.avatar.x > title.x {
            self.avatar.x - title.x
        } else {
            title.width
        }
    }

    /// Show the usable size on the captured frame throughout a resize.
    fn resize_dimensions(&mut self, window: Option<Uuid>, body: Rect, label: Rect) {
        if !self.drag.is_some_and(|drag| {
            drag.window == window
                && matches!(drag.kind, DragKind::Resize { .. } | DragKind::Divider)
        }) {
            return;
        }
        let size = format!(" {} × {} ", body.width, body.height);
        // Leave the corner grip or the rail's close button visible.
        if !label.is_empty() && size.width() <= usize::from(label.width.saturating_sub(3)) {
            let style = Style::default()
                .fg(self.theme.fuzzy_accent)
                .bg(self.theme.bg_light);
            self.buf.set_string(label.x, label.y, size, style);
        }
    }

    fn clickable_row(&mut self, area: Rect, label: &str, style: Style, hit: Hit) {
        if area.is_empty() {
            return;
        }
        let style = if self.pointer.is_some_and(|p| area.contains(p)) {
            style.bg(self.theme.bg_hover)
        } else {
            style
        };
        self.buf.set_style(area, style);
        self.buf
            .set_stringn(area.x, area.y, label, area.width as usize, style);
        self.hits.push((area, hit));
    }

    fn label(&mut self, area: Rect, label: &str, style: Style, hit: Hit) -> u16 {
        let width = area.width.min(label.width().try_into().unwrap_or(u16::MAX));
        if area.height == 0 || width == 0 {
            return 0;
        }
        let target = Rect::new(area.x, area.y, width, 1);
        let style = if self.pointer.is_some_and(|p| target.contains(p)) {
            style
                .bg(self.theme.bg_hover)
                .add_modifier(Modifier::UNDERLINED)
        } else {
            style
        };
        self.buf
            .set_stringn(area.x, area.y, label, width as usize, style);
        self.hits.push((target, hit));
        width
    }
}

impl Desktop {
    /// Purpose: Reserve space for the avatar before the desktop draws title buttons.
    /// Input: The workspace, the selected corner, and the alert state.
    /// Output: The avatar rectangle and its label.
    fn avatar(&self, flagged: bool) -> (Rect, String) {
        let work = self.workspace;
        let avatar = AVATARS[self.preferences.avatar % AVATARS.len()];
        let label = format!(" {avatar}{} ", if flagged { " !" } else { "" });
        let width = (label.width() as u16).min(work.width);
        let corner = self.preferences.corner % 4;
        let x = if matches!(corner, 1 | 2) {
            work.right() - width
        } else {
            work.x
        };
        let y = if corner < 2 {
            work.y
        } else {
            work.bottom().saturating_sub(2).max(work.y)
        };
        (Rect::new(x, y, width, 1), label)
    }

    /// Purpose: Capture the window and dock while the minimized entry still exists.
    /// Input: The window index, dock item, and direction of travel.
    /// Output: A full-size window image and the exact dock page for the transition.
    pub(super) fn window_animation(
        &mut self,
        index: usize,
        item: Hit,
        direction: Direction,
    ) -> Option<DockAnimation> {
        let dock = self.dock_layout()?;
        let slot = dock.items.iter().find(|i| i.hit == item)?.rect;
        let (avatar, _) = self.avatar(!self.attention_items().is_empty());
        let window = &mut self.windows[index];
        let rect = window.record.geometry.rect(self.workspace);
        if rect.is_empty() {
            return None;
        }
        let mut snapshot = Buffer::empty(rect);
        let mut frame = Paint {
            buf: &mut snapshot,
            hits: &mut Vec::new(),
            pointer: self.pointer,
            drag: None,
            avatar,
            theme: Theme::current(),
        };
        let id = window.record.id;
        draw_window(
            &mut frame,
            self.workspace,
            window,
            direction == Direction::Restore || (self.focused == Some(id) && !self.chat_focus),
            &self.preferences,
            self.settings_row,
            self.selection.as_ref(),
        );
        Some(DockAnimation {
            window: id,
            snapshot,
            dock,
            slot,
            direction,
            started: std::time::Instant::now(),
        })
    }

    fn dock_layout(&self) -> Option<DockLayout> {
        let work = self.workspace;
        dock_items(
            row(work, work.height.saturating_sub(1), 0),
            &self.preferences.pins,
            &self.windows,
            self.dock_index,
        )
    }

    /// Purpose: Draw back to front and reserve the rail for the session's actual chat.
    /// Input: The pager frame and its session chat renderer. Output: Composited cells.
    pub(crate) fn draw(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        draw_chat: impl FnOnce(Rect, &mut Buffer),
    ) {
        let mut chat_renderer = Some(draw_chat);
        let command_choices = self.command_choices();
        let has_alerts = !self.attention_items().is_empty();
        let items = self
            .menu_index
            .map(|_| self.menu_items())
            .unwrap_or_default();
        self.area = area;
        self.hits.clear();
        self.rail = if self.chat_open {
            self.chat_layout.rect(area)
        } else {
            Rect::default()
        };
        let floating = self.chat_layout.floating.is_some();
        let rail_width = if floating { 0 } else { self.rail.width };
        let work = Rect::new(area.x, area.y, area.width - rail_width, area.height);
        if self.workspace != work {
            self.dock_animation = None;
        }
        self.workspace = work;
        if area.is_empty() {
            return;
        }
        let (avatar_area, avatar_label) = self.avatar(has_alerts);
        let mut frame = Paint {
            buf,
            hits: &mut self.hits,
            pointer: self.pointer,
            drag: self.drag,
            avatar: avatar_area,
            theme: Theme::current(),
        };
        let theme = frame.theme;
        Clear.render(area, frame.buf);
        frame.buf.set_style(
            area,
            Style::default().bg(theme.bg_dark).fg(theme.text_primary),
        );
        if !work.is_empty() {
            frame.hits.push((work, Hit::Canvas));
            let actions = Style::default().fg(theme.fuzzy_accent);
            let back = frame.label(work, "‹ Chat", actions, Hit::Back);
            let path = format!("  {}  ", self.directory.path.display());
            frame.label(
                row(work, 0, back),
                &path,
                Style::default().fg(theme.path),
                Hit::Location(None),
            );
            let body = Rect::new(
                work.x,
                work.y + 1,
                work.width,
                work.height.saturating_sub(2),
            );
            draw_desktop_icons(
                &mut frame,
                body,
                &mut self.directory,
                &self.shortcuts,
                self.selected_shortcut,
                self.focused.is_none() && !self.chat_focus,
            );
            for window in &mut self.windows {
                if !window.record.minimized
                    && !self
                        .dock_animation
                        .as_ref()
                        .is_some_and(|a| a.window == window.record.id)
                {
                    if floating
                        && self.chat_open
                        && !self.chat_focus
                        && self.focused == Some(window.record.id)
                        && let Some(render) = chat_renderer.take()
                    {
                        draw_session_chat(&mut frame, self.rail, floating, self.chat_focus, render);
                    }
                    draw_window(
                        &mut frame,
                        work,
                        window,
                        self.focused == Some(window.record.id) && !self.chat_focus,
                        &self.preferences,
                        self.settings_row,
                        self.selection.as_ref(),
                    );
                }
            }
            if self.chat_open
                && let Some(render) = chat_renderer.take()
            {
                draw_session_chat(&mut frame, self.rail, floating, self.chat_focus, render);
            }
            let full = self
                .windows
                .iter()
                .rev()
                .find(|w| !w.record.minimized)
                .is_some_and(|w| w.record.geometry.placement == super::Placement::Maximized);
            let dockline = row(work, work.height - 1, 0);
            let mut prefix = format!("F{}  Desktop controls", self.preferences.prefix);
            if (self.focused.is_some() || self.chat_focus)
                && let Some((_, keys)) = self.preferences.snap_keys.chord()
            {
                let hint = format!(" · {keys}+Arrows snap");
                if prefix.width() + hint.width() + 2 <= usize::from(dockline.width) {
                    prefix.push_str(&hint);
                }
            }
            let msg = if self.leader {
                "arrows: halves · 1/3/7/9: corners · m: maximize · -: hide · Tab: next · d: dock · a: chat · Esc: leave"
            } else {
                self.message.as_deref().unwrap_or(&prefix)
            };
            if let Some(animation) = &self.dock_animation {
                animation.draw(frame.buf, frame.hits);
                draw_dock(&mut frame, &animation.dock, self.dock, Some(animation.slot));
            } else if self.dock != Dock::Hidden {
                if let Some(dock) = dock_items(
                    dockline,
                    &self.preferences.pins,
                    &self.windows,
                    self.dock_index,
                ) {
                    draw_dock(&mut frame, &dock, self.dock, None);
                }
            } else if !full || self.leader || self.message.is_some() {
                let style = Style::default().fg(theme.gray_bright).bg(theme.bg_light);
                let width = (msg.width().saturating_add(2)).min(dockline.width as usize) as u16;
                let tab = Rect::new(
                    dockline.x + (dockline.width - width) / 2,
                    dockline.y,
                    width,
                    1,
                );
                frame.label(tab, &format!(" {msg} "), style, Hit::Dock);
            }
            if !full || has_alerts || self.pointer.is_some_and(|p| avatar_area.contains(p)) {
                frame.label(
                    avatar_area,
                    &avatar_label,
                    Style::default()
                        .fg(if has_alerts {
                            theme.accent_error
                        } else {
                            theme.accent_assistant
                        })
                        .bg(theme.bg_highlight),
                    Hit::Avatar,
                );
            }
        }
        if self.chat_open
            && let Some(render) = chat_renderer.take()
        {
            draw_session_chat(&mut frame, self.rail, floating, self.chat_focus, render);
        }
        if let Some(index) = self.menu_index {
            let area = self.workspace;
            let width = area.width.min(64);
            let height = area
                .height
                .min(items.len().saturating_add(2).min(u16::MAX as usize) as u16);
            let panel = Rect::new(
                area.x + (area.width - width) / 2,
                area.y + (area.height - height) / 2,
                width,
                height,
            );
            Clear.render(panel, frame.buf);
            Block::bordered()
                .title(if self.instances.is_some() {
                    "Choose a window"
                } else {
                    "Needs attention"
                })
                .render(panel, frame.buf);
            let body = panel.inner(Margin::new(1, 1));
            let start = (index + 1).saturating_sub(body.height as usize);
            for (i, (label, hit)) in items
                .iter()
                .enumerate()
                .skip(start)
                .take(body.height as usize)
            {
                let style = Style::default().fg(theme.text_primary);
                frame.clickable_row(
                    row(body, (i - start) as u16, 0),
                    label,
                    if i == index {
                        style.bg(theme.bg_highlight)
                    } else {
                        style
                    },
                    hit.clone(),
                );
            }
        }
        if let Some((kind, text)) = &self.edit {
            let label = match kind {
                Edit::Folder(_) => "Open folder",
                Edit::AddPin => "Pin command",
            };
            let rect = Rect::new(
                area.x,
                area.y + area.height / 2,
                area.width,
                area.height
                    .saturating_sub(area.height / 2)
                    .min(if matches!(kind, Edit::AddPin) { 9 } else { 3 }),
            );
            Clear.render(rect, frame.buf);
            Paragraph::new(format!("{text}▏"))
                .block(Block::bordered().title(label))
                .style(Style::default().bg(theme.bg_light).fg(theme.text_primary))
                .render(rect, frame.buf);
            let body = rect.inner(Margin::new(1, 1));
            let count = body.height.saturating_sub(1) as usize;
            let first = (self.command_index + 1).saturating_sub(count);
            for (i, cmd) in command_choices.iter().enumerate().skip(first).take(count) {
                let style = Style::default().fg(theme.text_primary);
                frame.clickable_row(
                    row(body, 1 + (i - first) as u16, 0),
                    cmd,
                    if i == self.command_index {
                        style.bg(theme.bg_highlight)
                    } else {
                        style
                    },
                    Hit::Complete(cmd.clone()),
                );
            }
        }
    }

    pub(crate) fn chat_has_focus(&self) -> bool {
        self.chat_open && self.chat_focus
    }

    pub(crate) fn chat_at(&self, x: u16, y: u16) -> bool {
        self.hits
            .iter()
            .rev()
            .find(|(r, _)| r.contains(Position::new(x, y)))
            .is_some_and(|(_, hit)| matches!(hit, Hit::Chat))
    }

    pub(crate) fn chat_overlapped(&self) -> bool {
        let Some(index) = self
            .hits
            .iter()
            .position(|(_, hit)| matches!(hit, Hit::Chat))
        else {
            return false;
        };
        let body = self.hits[index].0;
        self.hits[index + 1..]
            .iter()
            .any(|(r, _)| r.intersects(body))
    }
}

fn draw_session_chat(
    frame: &mut Paint,
    rect: Rect,
    floating: bool,
    focused: bool,
    render: impl FnOnce(Rect, &mut Buffer),
) {
    if rect.is_empty() {
        return;
    }
    let theme = frame.theme;
    Clear.render(rect, frame.buf);
    let accent = if focused {
        theme.accent_assistant
    } else {
        theme.gray_bright
    };
    let style = Style::default().fg(accent).bg(theme.bg_light);
    let borders = if floating {
        Borders::ALL
    } else {
        Borders::TOP | Borders::LEFT
    };
    Block::default()
        .borders(borders)
        .border_style(style)
        .render(rect, frame.buf);
    let edge = if floating {
        rect
    } else {
        Rect::new(rect.x, rect.y, 1, rect.height)
    };
    frame.hits.push((edge, Hit::ChatResize));
    let title = row(rect, 0, 0);
    frame.buf.set_style(title, style);
    frame.hits.push((title, Hit::ChatTitle));
    frame.label(title, " ⠿  Session chat ", style, Hit::ChatTitle);
    let hide = frame.title_width(title).saturating_sub(3);
    if floating && hide >= 6 {
        let dock = if hide >= 26 { " Dock ⇥ " } else { " ⇥ " };
        frame.label(
            row(rect, 0, hide - 3 - dock.width() as u16),
            dock,
            style,
            Hit::RedockChat,
        );
        frame.label(row(rect, 0, hide - 3), " □ ", style, Hit::ZoomChat);
    }
    frame.label(row(rect, 0, hide), " × ", style, Hit::HideChat);
    if !floating && rect.height >= 5 {
        let edge = Rect::new(rect.x, rect.y + 1, 1, rect.height - 1);
        let hovered = frame.pointer.is_some_and(|p| edge.contains(p));
        let grip_style = if hovered {
            style.bg(theme.bg_hover).fg(theme.fuzzy_accent)
        } else {
            style
        };
        frame.buf.set_style(edge, grip_style);
        frame
            .buf
            .set_string(rect.x, rect.y + rect.height / 2, "⋮", grip_style);
    }
    if floating && rect.height > 1 {
        frame.label(
            row(rect, rect.height - 1, rect.width.saturating_sub(3)),
            "╱╱◢",
            style,
            Hit::ChatGrip,
        );
    }
    let body = if floating {
        rect.inner(Margin::new(1, 1))
    } else {
        Rect::new(rect.x + 1, rect.y + 1, rect.width - 1, rect.height - 1)
    };
    if !body.is_empty() {
        frame.hits.push((body, Hit::Chat));
        render(body, frame.buf);
    }
    let label = if floating {
        row(rect, rect.height - 1, 2)
    } else {
        row(rect, 0, 17)
    };
    frame.resize_dimensions(None, body, label);
}

fn row(rect: Rect, offset: u16, indent: u16) -> Rect {
    if offset >= rect.height || indent >= rect.width {
        return Rect::default();
    }
    Rect::new(rect.x + indent, rect.y + offset, rect.width - indent, 1)
}

fn draw_window(
    frame: &mut Paint,
    bounds: Rect,
    window: &mut Window,
    focused: bool,
    prefs: &super::Preferences,
    settings_row: usize,
    selection: Option<&super::selection::Selection>,
) {
    let rect = window.record.geometry.rect(bounds);
    if rect.is_empty() {
        return;
    }
    let id = window.record.id;
    let theme = frame.theme;
    let accent = if focused {
        theme.accent_assistant
    } else {
        theme.gray_bright
    };
    let style = Style::default().bg(theme.bg_base).fg(theme.text_primary);
    Clear.render(rect, frame.buf);
    let full = window.record.geometry.placement == super::Placement::Maximized;
    if !full {
        Block::default()
            .borders(Borders::ALL)
            .style(style)
            .border_style(Style::default().fg(accent))
            .render(rect, frame.buf);
        frame.hits.push((rect, Hit::Resize(id)));
        window_chrome(frame, rect, window, focused, accent);
    }
    let body = window.record.body(bounds);
    if !full {
        frame.resize_dimensions(Some(id), body, row(rect, rect.height - 1, 2));
    }
    if body.is_empty() {
        return;
    }
    frame.hits.push((body, Hit::Body(id)));
    match &mut window.surface {
        Surface::Files(dir) => {
            let mut x = frame.label(body, " ↑ ", style, Hit::Parent(Some(id)));
            x += frame.label(
                row(body, 0, x),
                " Show on desktop ",
                style,
                Hit::SetFolder(id),
            );
            frame.label(
                row(body, 0, x),
                &dir.path.display().to_string(),
                style,
                Hit::Location(Some(id)),
            );
            draw_file_list(
                frame,
                Rect::new(body.x, body.y + 1, body.width, body.height - 1),
                dir,
                id,
                focused,
            );
        }
        Surface::Settings => {
            let mut names = vec![
                format!("Avatar    {}", AVATARS[prefs.avatar % 4]),
                format!("Corner    {}", CORNERS[prefs.corner % 4]),
                format!(
                    "On quit   {}",
                    if prefs.reconnect {
                        "Keep apps and reconnect"
                    } else {
                        "Stop apps and restore layout"
                    }
                ),
                format!("Desktop shortcut prefix    F{}", prefs.prefix),
                match prefs.snap_keys.chord() {
                    Some((_, keys)) => format!("Snap      {keys}+Arrows"),
                    None => format!("Snap      F{} then arrows only", prefs.prefix),
                },
                "+ Pin command".into(),
            ];
            names.extend(prefs.pins.iter().map(|p| format!("Dock      {}", p.name)));
            let height = body.height.saturating_sub(1) as usize;
            let scroll = settings_row.saturating_add(1).saturating_sub(height);
            for (i, name) in names.iter().enumerate().skip(scroll).take(height) {
                let active = if focused && i == settings_row {
                    style.bg(theme.bg_highlight)
                } else {
                    style
                };
                frame.clickable_row(
                    row(body, (i - scroll) as u16, 0),
                    name,
                    active,
                    Hit::Setting(i),
                );
            }
            frame.buf.set_stringn(
                body.x,
                body.bottom() - 1,
                "Enter change · Del unpin · +/- reorder",
                body.width as usize,
                Style::default().fg(theme.gray_bright),
            );
        }
        Surface::Results { rows, selected } => {
            let visible = (body.height / 2).max(1) as usize;
            let first = (*selected + 1).saturating_sub(visible);
            for (i, item) in rows.iter().enumerate().skip(first).take(visible) {
                frame.clickable_row(
                    row(body, (i - first) as u16, 0),
                    &item.label,
                    if i == *selected {
                        style.bg(theme.bg_highlight)
                    } else {
                        style
                    },
                    Hit::ResultRow(id, i),
                );
            }
            if let Some(item) = rows.get(*selected) {
                Paragraph::new(item.detail.as_str())
                    .wrap(ratatui::widgets::Wrap { trim: false })
                    .style(style)
                    .render(
                        Rect::new(
                            body.x,
                            body.y + visible as u16,
                            body.width,
                            body.height.saturating_sub(visible as u16),
                        ),
                        frame.buf,
                    );
            }
        }
        Surface::Text(text) => Paragraph::new(text.as_str())
            .style(style)
            .render(body, frame.buf),
        Surface::Stopped => {
            frame.label(
                body,
                "Stopped · click or Enter to reopen",
                style,
                Hit::Restart(id),
            );
        }
        Surface::Terminal(pane) => {
            if !window.record.minimized
                && let Err(err) = pane.resize(body.width, body.height)
            {
                frame
                    .buf
                    .set_stringn(body.x, body.y, err.to_string(), body.width as usize, style);
                return;
            }
            pane.render(frame.buf, body, focused);
            // The PTY can be ready before the child draws its first prompt.
            if window.record.app == super::App::Agent
                && pane.is_running()
                && pane.error.is_none()
                && body.positions().all(|pos| frame.buf[pos].symbol() == " ")
            {
                centered(
                    frame.buf,
                    row(body, body.height / 2, 0),
                    "Starting Bladerunner…",
                    style,
                );
            }
            if let Some(selection) = selection.filter(|s| s.window == id) {
                selection.paint(frame.buf, body);
            }
            if let Some(error) = &pane.error {
                frame.label(
                    row(body, body.height - 1, 0),
                    error,
                    Style::default().fg(theme.accent_error),
                    Hit::Restart(id),
                );
            }
            if let Some(code) = pane.exit_code {
                frame.label(
                    row(body, body.height - 1, 0),
                    &format!("Exited {code} · reopen"),
                    style,
                    Hit::Restart(id),
                );
            }
        }
    }
    if full
        && frame
            .pointer
            .is_some_and(|p| p.y == rect.y && rect.contains(p))
    {
        window_chrome(frame, rect, window, focused, accent);
    }
}

fn window_chrome(
    frame: &mut Paint,
    rect: Rect,
    window: &Window,
    focused: bool,
    accent: ratatui::style::Color,
) {
    let id = window.record.id;
    let theme = frame.theme;
    let title = row(rect, 0, 0);
    frame.buf.set_style(
        title,
        Style::default().fg(accent).bg(if focused {
            theme.bg_highlight
        } else {
            theme.bg_light
        }),
    );
    if frame.pointer.is_some_and(|p| title.contains(p)) {
        frame
            .buf
            .set_style(title, Style::default().bg(theme.bg_hover));
    }
    frame.hits.push((title, Hit::Title(id)));
    let width = frame.title_width(title);
    if rect.width >= 20 {
        frame
            .buf
            .set_string(rect.x + 1, rect.y, "⠿ ", Style::default().fg(accent));
    }
    frame.buf.set_stringn(
        rect.x.saturating_add(if rect.width >= 20 { 3 } else { 1 }),
        rect.y,
        &window.record.name,
        width.saturating_sub(14) as usize,
        Style::default().fg(accent).add_modifier(Modifier::BOLD),
    );
    let mut x = width.saturating_sub(9);
    for (label, hit) in [
        (" − ", Hit::Minimize(id)),
        (" □ ", Hit::Maximize(id)),
        (" × ", Hit::Close(id)),
    ] {
        x += frame.label(row(rect, 0, x), label, Style::default().fg(accent), hit);
    }
    if rect.width >= 16 && window.record.geometry.placement != super::Placement::Maximized {
        if rect.height > 1 {
            frame.label(
                row(rect, rect.height - 1, rect.width - 3),
                "╱╱◢",
                Style::default().fg(accent),
                Hit::Grip(id),
            );
        }
        for (x, glyph) in [(rect.x, "┌"), (rect.right() - 1, "┐")] {
            frame.label(
                Rect::new(x, rect.y, 1, 1),
                glyph,
                Style::default().fg(accent),
                Hit::Resize(id),
            );
        }
    }
}

/// Draw each desktop item as a single selectable tile, including the space
/// between its icon and its filename. Use ordinary terminal-width characters.
fn draw_desktop_icons(
    frame: &mut Paint,
    area: Rect,
    dir: &mut Directory,
    shortcuts: &[super::state::Shortcut],
    selected_shortcut: Option<usize>,
    focused: bool,
) {
    if area.is_empty() {
        return;
    }
    if let Some(error) = &dir.error {
        frame.buf.set_stringn(
            area.x,
            area.y,
            error,
            area.width as usize,
            Style::default().fg(frame.theme.accent_error),
        );
        return;
    }
    let shortcuts: Vec<_> = shortcuts
        .iter()
        .enumerate()
        .filter(|(_, s)| s.folder == dir.path)
        .collect();
    let selected = selected_shortcut
        .and_then(|index| shortcuts.iter().position(|(i, _)| *i == index))
        .unwrap_or(shortcuts.len() + dir.selected);
    let columns = usize::from(icon_columns(area.width));
    let rows = usize::from((area.height / 5).max(1));
    dir.scroll = dir
        .scroll
        .min(selected / columns)
        .max((selected / columns + 1).saturating_sub(rows));
    let start = dir.scroll * columns;
    let width = area.width / columns as u16;
    for (slot, index) in (start..shortcuts.len() + dir.entries.len())
        .take(rows * columns)
        .enumerate()
    {
        let (art, name, hit, color) = if let Some((i, shortcut)) = shortcuts.get(index) {
            (
                COMMAND_ICON,
                shortcut.pin.name.as_str().into(),
                Hit::Shortcut(*i),
                frame.theme.accent_assistant,
            )
        } else {
            let file = index - shortcuts.len();
            let entry = &dir.entries[file];
            let (art, color) = if entry.directory {
                (FOLDER_ICON, frame.theme.path)
            } else if entry.executable {
                (COMMAND_ICON, frame.theme.accent_assistant)
            } else {
                (DOCUMENT_ICON, frame.theme.gray_bright)
            };
            (
                art,
                entry.path.file_name().unwrap_or_default().to_string_lossy(),
                Hit::File(None, file),
                color,
            )
        };
        let y = area.y + (slot / columns) as u16 * 5;
        let tile = Rect::new(
            area.x + (slot % columns) as u16 * width,
            y,
            width.saturating_sub(1).max(1),
            4.min(area.bottom() - y),
        );
        let selected = focused && selected == index;
        let mut style = Style::default().fg(frame.theme.text_primary);
        if selected {
            style = style
                .bg(frame.theme.bg_highlight)
                .add_modifier(Modifier::BOLD);
        }
        if frame.pointer.is_some_and(|pos| tile.contains(pos)) {
            style = style.bg(frame.theme.bg_hover);
        }
        frame.buf.set_style(tile, style);
        let label = crate::render::line_utils::truncate_str(&name, tile.width as usize);
        for (i, line) in art
            .iter()
            .take(tile.height.saturating_sub(1) as usize)
            .enumerate()
        {
            centered(frame.buf, row(tile, i as u16, 0), line, style.fg(color));
        }
        centered(frame.buf, row(tile, tile.height - 1, 0), &label, style);
        frame.hits.push((tile, hit));
    }
}

const FOLDER_ICON: [&str; 3] = ["╭──╮   ", "├──┴──╮", "╰─────╯"];
const DOCUMENT_ICON: [&str; 3] = ["┌───╮", "│ ≡ │", "└───┘"];
const COMMAND_ICON: [&str; 3] = ["╭─────╮", "│ ›_  │", "╰─────╯"];

pub(super) fn icon_columns(width: u16) -> u16 {
    (width / 20).max(1)
}

fn centered(buf: &mut Buffer, area: Rect, text: &str, style: Style) {
    let width = text.width().min(area.width as usize) as u16;
    buf.set_stringn(
        area.x + (area.width - width) / 2,
        area.y,
        text,
        width as usize,
        style,
    );
}

/// Files uses full-width rows so the same click works on the name or its padding.
fn draw_file_list(frame: &mut Paint, area: Rect, dir: &mut Directory, id: Uuid, focused: bool) {
    if area.is_empty() {
        return;
    }
    if let Some(err) = &dir.error {
        frame.buf.set_stringn(
            area.x,
            area.y,
            err,
            area.width as usize,
            Style::default().fg(frame.theme.accent_error),
        );
        return;
    }
    dir.scroll = dir
        .scroll
        .min(dir.selected)
        .max((dir.selected + 1).saturating_sub(area.height as usize));
    for (n, entry) in dir
        .entries
        .iter()
        .skip(dir.scroll)
        .take(area.height as usize)
        .enumerate()
    {
        let index = dir.scroll + n;
        let area = row(area, n as u16, 0);
        let icon = if entry.directory {
            "▸"
        } else if entry.executable {
            "›"
        } else {
            "≡"
        };
        let name = entry.path.file_name().unwrap_or_default().to_string_lossy();
        let mut style = Style::default().fg(if entry.directory {
            frame.theme.path
        } else {
            frame.theme.text_primary
        });
        if focused && index == dir.selected {
            style = style.bg(frame.theme.bg_highlight);
        }
        if frame.pointer.is_some_and(|p| area.contains(p)) {
            style = style.bg(frame.theme.bg_hover);
        }
        frame.buf.set_style(area, style);
        frame.buf.set_stringn(
            area.x,
            area.y,
            format!(" {icon}  {name}"),
            area.width as usize,
            style,
        );
        frame.hits.push((area, Hit::File(Some(id), index)));
    }
}

fn draw_dock(frame: &mut Paint, layout: &DockLayout, dock: Dock, highlight: Option<Rect>) {
    let style = Style::default()
        .bg(frame.theme.bg_light)
        .fg(frame.theme.text_primary);
    Clear.render(layout.area, frame.buf);
    frame.buf.set_style(layout.area, style);
    frame.hits.push((layout.area, Hit::Dock));
    for item in &layout.items {
        let style = if highlight == Some(item.rect) {
            style
                .bg(frame.theme.bg_highlight)
                .fg(frame.theme.accent_assistant)
        } else if dock == Dock::Focused && item.selected {
            style.bg(frame.theme.bg_highlight)
        } else {
            style
        };
        frame.clickable_row(item.rect, &item.label, style, item.hit.clone());
    }
}

pub(super) struct DockLayout {
    area: Rect,
    items: Vec<DockItem>,
}

struct DockItem {
    rect: Rect,
    label: String,
    hit: Hit,
    selected: bool,
}

pub(super) fn dock_hit(desktop: &Desktop, pos: Position) -> Option<Hit> {
    let workspace = desktop.workspace;
    if (desktop.dock == Dock::Hidden && desktop.dock_animation.is_none())
        || !workspace.contains(pos)
        || pos.y != workspace.bottom() - 1
    {
        return None;
    }
    let live;
    let dock = if let Some(animation) = &desktop.dock_animation {
        &animation.dock
    } else {
        live = desktop.dock_layout()?;
        &live
    };
    if !dock.area.contains(pos) {
        return None;
    }
    Some(
        dock.items
            .iter()
            .find(|i| i.rect.contains(pos))
            .map_or(Hit::Dock, |i| i.hit.clone()),
    )
}

fn dock_items(
    area: Rect,
    pins: &[super::Pin],
    windows: &[Window],
    index: usize,
) -> Option<DockLayout> {
    use super::App;
    let entries = pins
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let icon = match p.app {
                App::Files => "▤",
                App::Shell => "›_",
                App::Agent => "◈",
                App::Settings => "☷",
                _ => "▣",
            };
            (format!(" {icon} {} ", p.name), Hit::Pin(i))
        })
        .chain(
            windows
                .iter()
                .filter(|w| w.record.minimized)
                .map(|w| (format!(" ▣ {} ", w.record.name), Hit::Restore(w.record.id))),
        )
        .collect::<Vec<_>>();
    if entries.is_empty() || area.is_empty() {
        return None;
    }
    let natural: usize = entries.iter().map(|(label, _)| label.width()).sum();
    let width = usize::from(area.width);
    let select = index.min(entries.len() - 1);
    let overflow = natural > width && width >= 7;
    let budget = width - if overflow { 6 } else { 0 };
    let mut start = select;
    let mut used = entries[select].0.width().min(budget);
    while start > 0 && used + entries[start - 1].0.width() <= budget {
        start -= 1;
        used += entries[start].0.width();
    }
    let mut end = select + 1;
    while end < entries.len() && used + entries[end].0.width() <= budget {
        used += entries[end].0.width();
        end += 1;
    }
    let dock_width = used + if overflow { 6 } else { 0 };
    let dock = Rect::new(
        area.x + (area.width - dock_width as u16) / 2,
        area.y,
        dock_width as u16,
        1,
    );
    let mut items = Vec::new();
    let mut x = 0;
    if overflow {
        if start > 0 {
            items.push(DockItem {
                rect: Rect::new(dock.x, dock.y, 3, 1),
                label: " ‹ ".into(),
                hit: Hit::DockPage(start - 1),
                selected: false,
            });
        }
        x = 3;
    }
    for (offset, (label, hit)) in entries[start..end].iter().enumerate() {
        let label = crate::render::line_utils::truncate_str(label, budget);
        let width = label.width() as u16;
        items.push(DockItem {
            rect: Rect::new(dock.x + x, dock.y, width, 1),
            label,
            hit: hit.clone(),
            selected: start + offset == select,
        });
        x += width;
    }
    if overflow && end < entries.len() {
        items.push(DockItem {
            rect: Rect::new(dock.right() - 3, dock.y, 3, 1),
            label: " › ".into(),
            hit: Hit::DockPage(end),
            selected: false,
        });
    }
    Some(DockLayout { area: dock, items })
}
