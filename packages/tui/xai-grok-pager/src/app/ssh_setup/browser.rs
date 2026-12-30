//! Purpose: Choose a remote folder without a chat transfer.
//! Input: One host, the original path, and terminal events.
//! Output: A literal path for the confirmation page.

use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{ListState, Paragraph, Widget, Wrap};
use tokio::sync::oneshot;

use crate::render::line_utils::{shorten_path, truncate_str};
use crate::ssh::{
    Connection,
    folders::{self, Directory, Folder},
};
use crate::theme::Theme;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    Table,
    Finder,
}

#[derive(Default)]
pub(super) struct Tabs {
    table: Rect,
    finder: Rect,
}

impl Tabs {
    /// Purpose: Keep both view buttons available on the path field and in the browser.
    /// Input: One line of the panel. Output: The two mouse targets.
    pub(super) fn draw(&mut self, buf: &mut Buffer, row: Rect, theme: &Theme, mode: Option<Mode>) {
        let label = if mode.is_none() {
            "Browse  "
        } else {
            "View    "
        };
        let muted = Style::default().fg(theme.text_secondary);
        buf.set_string(row.x, row.y, label, muted);
        self.table = Rect::new(row.x + 8, row.y, 7, 1);
        self.finder = Rect::new(row.x + 16, row.y, 8, 1);
        for (area, view, text) in [
            (self.table, Mode::Table, " Table "),
            (self.finder, Mode::Finder, " Finder "),
        ] {
            let style = if mode == Some(view) {
                Style::default()
                    .bg(theme.bg_highlight)
                    .fg(theme.accent_user)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().bg(theme.bg_dark).fg(theme.text_primary)
            };
            buf.set_string(area.x, area.y, text, style);
        }
        let hint = if row.width < 39 {
            "Tab"
        } else if mode.is_none() {
            "Tab to browse"
        } else {
            "Tab to switch"
        };
        buf.set_string(row.x + 26, row.y, hint, muted);
    }

    pub(super) fn pick(&self, event: &Event, current: Option<Mode>) -> Option<Mode> {
        if self.table.is_empty() {
            return None;
        }
        match event {
            Event::Key(k) if k.kind == KeyEventKind::Press && k.code == KeyCode::Tab => {
                Some(if current == Some(Mode::Table) {
                    Mode::Finder
                } else {
                    Mode::Table
                })
            }
            Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                let pos = Position::new(m.column, m.row);
                if self.table.contains(pos) {
                    Some(Mode::Table)
                } else if self.finder.contains(pos) {
                    Some(Mode::Finder)
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

/// Purpose: Keep a single SSH connection and selection across both views.
/// Input: The folder page. Output: A choice or a return to the original field.
pub(super) struct Browser {
    host: String,
    ssh: Result<Arc<Connection>, String>,
    path: String,
    pending: Option<oneshot::Receiver<anyhow::Result<Directory>>>,
    error: Option<String>,
    folders: Vec<Folder>,
    filter: String,
    visible: Vec<usize>,
    state: ListState,
    mode: Mode,
    tabs: Tabs,
    rows: Rect,
    places: Vec<(Rect, String)>,
}

impl Browser {
    pub(super) fn start(host: &str, path: &str, mode: Mode) -> Self {
        let mut browser = Self::new(host, mode);
        browser.open(if path.is_empty() { "." } else { path }.to_owned());
        browser
    }

    fn new(host: &str, mode: Mode) -> Self {
        Self {
            host: host.to_owned(),
            ssh: Connection::new(host)
                .map(Arc::new)
                .map_err(|e| e.to_string()),
            path: String::new(),
            pending: None,
            error: None,
            folders: Vec::new(),
            filter: String::new(),
            visible: Vec::new(),
            state: ListState::default(),
            mode,
            tabs: Tabs::default(),
            rows: Rect::default(),
            places: Vec::new(),
        }
    }

    pub(super) fn loading(&self) -> bool {
        self.pending.is_some()
    }

    /// Purpose: Consume only the reply for the current path.
    /// Input: A UI tick. Output: True once the browser needs a redraw.
    pub(super) fn poll(&mut self) -> bool {
        let Some(rx) = &mut self.pending else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Err(_) => Err(anyhow::anyhow!("Folder lookup stopped.")),
        };
        self.pending = None;
        match result {
            Ok(dir) => {
                self.path = dir.path;
                self.folders = dir.folders;
                self.filter_rows();
            }
            Err(error) => self.error = Some(error.to_string()),
        }
        true
    }

    pub(super) fn selection(&self) -> Option<String> {
        if self.loading() || self.error.is_some() {
            return None;
        }
        let index = self.state.selected()?;
        if index == 0 && self.filter.is_empty() {
            return Some(self.path.clone());
        }
        let folder = self.folder_at(index)?;
        if folder.access == "Restricted" {
            return None;
        }
        Some(format!(
            "{}/{}",
            self.path.trim_end_matches('/'),
            folder.name
        ))
    }

    /// Purpose: Navigate the host or filter the current list without a new SSH request per key.
    /// Input: An event that the modal did not consume. Output: Whether to redraw.
    pub(super) fn input(&mut self, event: &Event) -> bool {
        if let Some(mode) = self.tabs.pick(event, Some(self.mode)) {
            self.mode = mode;
            return true;
        }
        if self.loading() {
            return false;
        }
        match event {
            Event::Mouse(m) => {
                let pos = Position::new(m.column, m.row);
                if m.kind == MouseEventKind::Down(MouseButton::Left)
                    && let Some((_, path)) = self.places.iter().find(|(area, _)| area.contains(pos))
                {
                    self.open(path.clone());
                    return true;
                }
                if !self.rows.contains(pos) {
                    return false;
                }
                match m.kind {
                    MouseEventKind::ScrollDown => self.move_by(1),
                    MouseEventKind::ScrollUp => self.move_by(-1),
                    MouseEventKind::Down(MouseButton::Left) => {
                        let index = self.state.offset() + usize::from(m.row - self.rows.y);
                        if index >= self.row_count() {
                            return false;
                        }
                        self.state.select(Some(index));
                        if m.column >= self.rows.right() - 3 {
                            self.open_selected();
                        }
                    }
                    _ => return false,
                }
            }
            Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Up => self.move_by(-1),
                KeyCode::Down => self.move_by(1),
                KeyCode::Right => self.open_selected(),
                KeyCode::Left => self.open(parent(&self.path).to_owned()),
                KeyCode::Home => self.open("~".into()),
                KeyCode::Backspace if !self.filter.is_empty() => {
                    self.filter.pop();
                    self.filter_rows();
                }
                KeyCode::Char(c)
                    if !c.is_control() && (k.modifiers - KeyModifiers::SHIFT).is_empty() =>
                {
                    self.filter.push(c);
                    self.filter_rows();
                }
                _ => return false,
            },
            _ => return false,
        }
        true
    }

    fn open_selected(&mut self) {
        if let Some(path) = self.selection()
            && path != self.path
        {
            self.open(path);
        }
    }

    fn open(&mut self, path: String) {
        self.path = path;
        self.filter.clear();
        self.folders.clear();
        self.visible.clear();
        self.state = ListState::default();
        self.rows = Rect::default();
        self.places.clear();
        self.error = None;
        match &self.ssh {
            Ok(ssh) => self.pending = Some(folders::list(ssh.clone(), self.path.clone())),
            Err(message) => self.error = Some(message.clone()),
        }
    }

    fn move_by(&mut self, delta: isize) {
        if let Some(i) = self.state.selected() {
            self.state.select(Some(
                i.saturating_add_signed(delta).min(self.row_count() - 1),
            ));
        }
    }

    /// Purpose: Hide dot folders until the user types a dot.
    /// Input: The filter and the current directory. Output: Row indices for both views.
    fn filter_rows(&mut self) {
        let query = self.filter.to_lowercase();
        self.visible.clear();
        for (index, folder) in self.folders.iter().enumerate() {
            if folder.name.starts_with('.') && !query.starts_with('.') {
                continue;
            }
            if folder.name.to_lowercase().contains(&query) {
                self.visible.push(index);
            }
        }
        self.state = ListState::default().with_selected((self.row_count() > 0).then_some(0));
    }

    fn row_count(&self) -> usize {
        self.visible.len() + usize::from(self.filter.is_empty())
    }

    fn folder_at(&self, row: usize) -> Option<&Folder> {
        let i = row.checked_sub(usize::from(self.filter.is_empty()))?;
        Some(&self.folders[*self.visible.get(i)?])
    }

    /// Purpose: Keep the current host, path, and choice visible in either layout.
    /// Input: The modal body. Output: A local folder choice, never a transfer action.
    pub(super) fn draw(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        theme: &Theme,
    ) -> (Option<&'static str>, &'static str) {
        let (x, y, w) = (area.x, area.y, area.width);
        let width = w as usize;
        let muted = Style::default().fg(theme.text_secondary);
        let bold = Style::default()
            .fg(theme.accent_user)
            .add_modifier(Modifier::BOLD);
        buf.set_string(
            x,
            y,
            truncate_str(&format!("SSH  /  {}", self.host), width),
            bold,
        );
        buf.set_string(x, y + 1, shorten_path(&self.path, width), muted);
        self.tabs
            .draw(buf, Rect::new(x, y + 2, w, 1), theme, Some(self.mode));
        self.places.clear();
        self.rows = Rect::default();
        let gap = u16::from(area.height >= 11);
        let mut list = Rect::new(x, y + 3 + gap, w, area.height - 4 - gap);
        if self.loading() || self.error.is_some() {
            let message = self.error.as_deref().unwrap_or("Reading folders…");
            Paragraph::new(message)
                .wrap(Wrap { trim: true })
                .render(list, buf);
            return (None, "Back");
        }
        if w >= 59 {
            for (start, label, path) in [
                (area.right() - 18, " ← Parent ", parent(&self.path)),
                (area.right() - 7, " Home  ", "~"),
            ] {
                let button = Rect::new(start, y + 2, label.chars().count() as u16, 1);
                buf.set_string(start, y + 2, label, muted.bg(theme.bg_dark));
                self.places.push((button, path.to_owned()));
            }
        }
        if self.mode == Mode::Finder {
            self.sidebar(buf, &mut list, theme);
        }
        self.draw_rows(buf, list, theme);
        let hint = if !self.filter.is_empty() {
            format!("Filter  {}", self.filter)
        } else if width >= 63 {
            "↑↓ Select   → Open   ← Parent   Type to filter   . Hidden".into()
        } else {
            "↑↓ Select  → Open  ← Parent".into()
        };
        buf.set_stringn(x, area.bottom() - 1, hint, width, muted);
        (self.selection().map(|_| "Use folder"), "Back")
    }

    /// Purpose: Limit work to visible folders, even for a large directory.
    /// Input: The list bounds and selection. Output: Rows and the offset for mouse input.
    fn draw_rows(&mut self, buf: &mut Buffer, list: Rect, theme: &Theme) {
        let muted = Style::default().fg(theme.text_secondary);
        let columns = self.mode == Mode::Table && list.width >= 46;
        buf.set_string(list.x + 3, list.y, "Name", muted);
        if columns {
            buf.set_string(list.right() - 27, list.y, "Kind      Access", muted);
        }
        self.rows = Rect::new(list.x, list.y + 1, list.width, list.height - 1);
        let Some(index) = self.state.selected() else {
            buf.set_string(list.x + 3, list.y + 1, "No matches", muted);
            return;
        };
        let lines = usize::from(self.rows.height);
        let top = self
            .state
            .offset()
            .clamp((index + 1).saturating_sub(lines), index);
        *self.state.offset_mut() = top;
        for i in top..self.row_count().min(top + lines) {
            let y = self.rows.y + (i - top) as u16;
            let style = if i == index {
                let active = Style::default()
                    .fg(theme.accent_user)
                    .bg(theme.bg_highlight)
                    .add_modifier(Modifier::BOLD);
                buf.set_style(Rect::new(list.x, y, list.width, 1), active);
                buf.set_string(list.x + 1, y, "›", active);
                active
            } else {
                Style::default()
            };
            let Some(folder) = self.folder_at(i) else {
                buf.set_string(list.x + 3, y, "This folder", style);
                continue;
            };
            let width = usize::from(list.width) - if columns { 31 } else { 6 };
            buf.set_string(list.x + 3, y, truncate_str(&folder.name, width), style);
            if columns {
                buf.set_string(list.right() - 27, y, folder.kind, muted);
                buf.set_string(list.right() - 17, y, folder.access, muted);
            }
            let arrow = if folder.access == "Restricted" {
                "×"
            } else {
                "›"
            };
            buf.set_string(list.right() - 2, y, arrow, muted);
        }
    }

    /// Purpose: Provide Finder shortcuts to home, root, and the current path.
    /// Input: The full list area. Output: The space left for the folder column.
    fn sidebar(&mut self, buf: &mut Buffer, list: &mut Rect, theme: &Theme) {
        let width = (list.width / 3).min(24);
        let muted = Style::default().fg(theme.text_secondary);
        let mut links = vec![("Root", "/"), ("Home", "~")];
        let mut path = self.path.as_str();
        let mut ancestors = Vec::new();
        while !matches!(path, "/" | "~") && ancestors.len() + 3 < usize::from(list.height) {
            ancestors.push((path.rsplit('/').next().unwrap(), path));
            path = parent(path);
        }
        links.extend(ancestors.into_iter().rev());
        let side = Rect::new(list.x, list.y, width, list.height);
        buf.set_style(side, Style::default().bg(theme.bg_dark));
        buf.set_string(side.x + 1, side.y, "Places", muted);
        for (i, (label, path)) in links.into_iter().enumerate().take(side.height as usize - 1) {
            let row = Rect::new(side.x, side.y + 1 + i as u16, width, 1);
            let style = if path == self.path {
                Style::default().bg(theme.bg_highlight)
            } else {
                Style::default()
            };
            buf.set_style(row, style);
            buf.set_string(
                row.x + 1,
                row.y,
                truncate_str(label, width as usize - 2),
                style,
            );
            self.places.push((row, path.into()));
        }
        list.x += width + 1;
        list.width -= width + 1;
    }
}

fn parent(path: &str) -> &str {
    if path == "~" {
        return "~/..";
    }
    match path.trim_end_matches('/').rsplit_once('/') {
        Some((parent, _)) if !parent.is_empty() => parent,
        _ => "/",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, MouseEvent};

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn click(column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn loaded() -> Browser {
        let mut browser = Browser::new("studio", Mode::Table);
        let (tx, rx) = oneshot::channel();
        browser.pending = Some(rx);
        assert!(!browser.poll());
        assert!(browser.selection().is_none());
        let folders = [".config", "Alpha", "项目 files"].map(|name| Folder {
            name: name.into(),
            kind: "Folder",
            access: "Read/write",
        });
        assert!(
            tx.send(Ok(Directory {
                path: "/home/me".into(),
                folders: folders.into(),
            }))
            .is_ok()
        );
        assert!(browser.poll());
        browser
    }

    #[test]
    fn ssh_folder_views_keep_one_selection_and_support_mouse_and_hidden_rows() {
        let mut browser = loaded();
        let area = Rect::new(0, 0, 66, 14);
        let mut buf = Buffer::empty(area);
        browser.draw(&mut buf, area, &Theme::current());
        assert_eq!(browser.row_count(), 3);
        assert_eq!(browser.selection().as_deref(), Some("/home/me"));
        browser.input(&click(browser.rows.x + 3, browser.rows.y + 2));
        browser.input(&click(browser.tabs.finder.x, browser.tabs.finder.y));
        assert!(browser.mode == Mode::Finder);
        assert_eq!(browser.selection().as_deref(), Some("/home/me/项目 files"));
        browser.draw(&mut buf, area, &Theme::current());
        assert!(browser.places.iter().any(|(_, path)| path == "/home"));
        browser.input(&key(KeyCode::Char('.')));
        assert_eq!(browser.selection().as_deref(), Some("/home/me/.config"));
        browser.input(&key(KeyCode::Char('z')));
        assert!(browser.selection().is_none());
        browser.input(&key(KeyCode::Backspace));
        assert_eq!(browser.selection().as_deref(), Some("/home/me/.config"));
        let small = Rect::new(0, 0, 30, 7);
        browser.draw(&mut Buffer::empty(small), small, &Theme::current());
    }

    #[test]
    fn ssh_folder_browser_cannot_submit_an_error_or_late_reply() {
        let mut browser = loaded();
        let (tx, rx) = oneshot::channel();
        browser.pending = Some(rx);
        assert!(tx.send(Err(anyhow::anyhow!("no access"))).is_ok());
        assert!(browser.poll());
        assert!(browser.selection().is_none());
        let (tx, rx) = oneshot::channel();
        browser.pending = Some(rx);
        drop(browser);
        assert!(tx.is_closed());
    }
}
