//! Purpose: Guide a user from the SSH menu to a specific session or folder.
//! Input: Local aliases, remote session metadata and terminal events.
//! Output: The same arguments that the user can supply to /ssh.

use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListState, Paragraph, StatefulWidget, Widget, Wrap};

use super::Choice;
use super::browser::{Browser, Tabs};
use crate::input::line_editor::{LineEditOutcome, LineEditor};
use crate::render::line_utils::truncate_str;
use crate::ssh::RemoteSession;
use crate::theme::Theme;
use crate::views::picker::render_line_editor_search_bar_with_label;

enum Page {
    Menu,
    Host { verb: String, aliases: Vec<String> },
    Folder { verb: String, host: String },
    Sessions,
}

struct Row {
    value: String,
    label: String,
    detail: String,
}

/// Purpose: Keep the selected row and the input field independent of the chat draft.
/// Input: The page and its choices. Output: A selection or a literal path.
pub(in crate::app) struct Picker {
    page: Page,
    title: String,
    hint: String,
    field: LineEditor,
    rows: Vec<Row>,
    state: ListState,
    area: Rect,
    tabs: Tabs,
    browser: Option<Box<Browser>>,
}

impl Picker {
    /// Purpose: Offer only actions that apply to the current side of the SSH link.
    /// Input: The remote host, if any, and the availability of a saved chat.
    /// Output: The first page. No SSH process starts here.
    pub(in crate::app) fn menu(remote: Option<&str>, can_copy: bool) -> Self {
        let (title, hint) = match remote {
            Some(host) => (format!("SSH  ·  {host}"), "Commands run on this host."),
            None => ("SSH".to_owned(), "Choose how to connect."),
        };
        let mut menu = Self::new(Page::Menu, title, hint);
        if remote.is_some() {
            menu.add(
                "local",
                "Return with chat",
                "Copy this chat back to this computer",
            );
            menu.add("detach", "Detach", "Leave the remote session running");
            menu.add("new", "New remote chat", "Use the same host and folder");
            menu.add(
                "new local",
                "New local chat",
                "Open a new tab on this computer",
            );
        } else {
            if can_copy {
                menu.add(
                    "portal",
                    "Continue this chat",
                    "Copy the conversation to a host",
                );
            }
            menu.add("new", "New remote chat", "Start fresh in a new tab");
            menu.add("list", "Resume a chat", "Browse recent sessions on a host");
            menu.add("check", "Check a host", "Verify SSH and set up Bladerunner");
            menu.add("login", "Sign in", "Use a device code on a host");
        }
        menu
    }

    /// Purpose: Show configured aliases before the user starts a connection.
    /// Input: A local SSH action. Output: The host field and the alias list.
    pub(in crate::app) fn hosts(verb: &str) -> Self {
        let title = match verb {
            "portal" => "Continue this chat",
            "new" => "New remote chat",
            "login" => "Sign in",
            "check" | "install" => "Check a host",
            _ => "Resume a chat",
        };
        let mut picker = Self::new(
            Page::Host {
                verb: verb.to_owned(),
                aliases: crate::ssh::hosts::configured(),
            },
            format!("SSH  /  {title}"),
            "Select an alias or type user@host.",
        );
        picker.filter_hosts();
        picker
    }

    /// Purpose: Let the user identify a chat by title and folder.
    /// Input: The host and recent chats. Output: One resume action per UUID.
    pub(in crate::app) fn sessions(host: &str, sessions: Vec<RemoteSession>) -> Self {
        let mut picker = Self::new(
            Page::Sessions,
            format!("SSH  /  Resume on {host}"),
            "Resume in Ask mode.",
        );
        for session in sessions {
            let label = if session.title.is_empty() {
                &session.folder
            } else {
                &session.title
            };
            picker.add(
                &format!("resume {host} {}", session.id),
                label,
                &format!("{}  ·  {}", session.folder, session.id),
            );
        }
        picker
    }

    pub(super) fn height(&self) -> u16 {
        if self.browsing() {
            return 23;
        }
        match self.page {
            Page::Menu => 8 + self.rows.len() as u16,
            Page::Host { .. } => 10 + self.rows.len().clamp(2, 6) as u16,
            Page::Folder { ref host, .. } => 15 + host.len().div_ceil(30) as u16,
            Page::Sessions => 10 + self.rows.len().clamp(2, 7) as u16,
        }
    }

    pub(super) fn browsing(&self) -> bool {
        self.browser.is_some()
    }

    pub(super) fn loading(&self) -> bool {
        self.browser.as_ref().is_some_and(|b| b.loading())
    }

    pub(super) fn poll(&mut self) -> bool {
        self.browser.as_mut().is_some_and(|b| b.poll())
    }

    pub(super) fn navigation(&self) -> Option<&'static str> {
        (self.rows.len() > 1).then_some("↑↓  Navigate")
    }

    pub(super) fn has_typed_host(&self) -> bool {
        matches!(self.page, Page::Host { .. })
            && self
                .selected()
                .is_some_and(|row| row.value == self.field.text().trim())
    }

    pub(super) fn back(&mut self) -> Choice {
        if self.browser.take().is_some() {
            self.tabs = Tabs::default();
            return Choice::Changed;
        }
        match &self.page {
            Page::Menu => Choice::Dismiss,
            Page::Folder { verb, host } => {
                let mut previous = Self::hosts(verb);
                previous.field.set_text(host.clone());
                previous.filter_hosts();
                *self = previous;
                Choice::Changed
            }
            Page::Host { .. } | Page::Sessions => Choice::Run(String::new()),
        }
    }

    /// Purpose: Keep host and path arguments literal, even if the path contains quotes.
    /// Input: The visible selection. Output: A new page or an SSH command.
    pub(super) fn accept(&mut self) -> Choice {
        if let Some(browser) = &self.browser {
            if let Some(path) = browser.selection() {
                self.field.set_text(path);
                self.browser = None;
                self.tabs = Tabs::default();
            }
            return Choice::Changed;
        }
        if let Page::Folder { verb, host } = &self.page {
            let mut args = vec![verb.as_str(), host.as_str()];
            if !self.field.text().is_empty() {
                args.push(self.field.text());
            }
            return Choice::Run(shlex::try_join(args).expect("editor excludes NUL"));
        }
        let Some(row) = self.selected() else {
            return Choice::Changed;
        };
        let Page::Host { verb, .. } = &self.page else {
            return Choice::Run(row.value.clone());
        };
        let host = row.value.clone();
        if !matches!(verb.as_str(), "new" | "portal") {
            return Choice::Run(format!("{verb} {host}"));
        }
        self.page = Page::Folder {
            verb: verb.clone(),
            host,
        };
        self.field.reset();
        self.rows.clear();
        self.area = Rect::default();
        Choice::Changed
    }

    /// Purpose: Navigate the list or edit the field without a submit on paste.
    /// Input: A terminal event. Output: Whether the panel needs a redraw.
    pub(super) fn input(&mut self, event: &Event) -> bool {
        if let Page::Folder { host, .. } = &self.page {
            if let Some(browser) = &mut self.browser {
                return browser.input(event);
            }
            if let Some(mode) = self.tabs.pick(event, None) {
                self.browser = Some(Box::new(Browser::start(host, self.field.text(), mode)));
                return true;
            }
        }
        let editable = matches!(self.page, Page::Host { .. } | Page::Folder { .. });
        let edit = match event {
            Event::Mouse(m) if self.area.contains(Position::new(m.column, m.row)) => {
                match m.kind {
                    MouseEventKind::ScrollUp => return self.move_by(-1),
                    MouseEventKind::ScrollDown => return self.move_by(1),
                    MouseEventKind::Down(MouseButton::Left) => {
                        let index = self.state.offset() + usize::from(m.row - self.area.y);
                        if index < self.rows.len() {
                            self.state.select(Some(index));
                            return true;
                        }
                    }
                    _ => {}
                }
                return false;
            }
            Event::Paste(text) if editable => {
                self.field
                    .insert_paste_with_policy(text, |c| !c.is_control(), usize::MAX)
            }
            Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Up => return self.move_by(-1),
                KeyCode::Down => return self.move_by(1),
                KeyCode::Tab if matches!(self.page, Page::Host { .. }) => {
                    let Some(row) = self.selected() else {
                        return false;
                    };
                    self.field.set_text(row.value.clone());
                    LineEditOutcome::TextChanged
                }
                _ if editable => self
                    .field
                    .handle_key_with_insert_policy(k, |c| !c.is_control()),
                _ => return false,
            },
            _ => return false,
        };
        if edit == LineEditOutcome::TextChanged {
            self.filter_hosts();
        }
        matches!(
            edit,
            LineEditOutcome::TextChanged | LineEditOutcome::CursorChanged
        )
    }

    /// Purpose: Reserve a fixed footer and scroll the selected entry into view.
    /// Input: The panel body. Output: Labels for the visible footer actions.
    pub(super) fn draw(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        theme: &Theme,
    ) -> (Option<&'static str>, &'static str) {
        if let Some(browser) = &mut self.browser {
            return browser.draw(buf, area, theme);
        }
        let muted = Style::default().fg(theme.text_secondary);
        let accent = Style::default()
            .fg(theme.accent_user)
            .add_modifier(Modifier::BOLD);
        let width = area.width as usize;
        buf.set_stringn(
            area.x,
            area.y,
            truncate_str(&self.title, width),
            width,
            accent,
        );
        if let Page::Folder { verb, host } = &self.page {
            return Self::draw_folder(buf, area, theme, verb, host, &self.field, &mut self.tabs);
        }
        let hint = if width < 34 && matches!(self.page, Page::Host { .. }) {
            "Select or type user@host."
        } else {
            self.hint.as_str()
        };
        buf.set_stringn(area.x, area.y + 1, hint, width, muted);
        let mut top = area.y + 3;
        let bottom = area.bottom();
        if matches!(self.page, Page::Host { .. }) {
            Self::draw_field(&self.field, buf, area, top, " Host    ", theme);
            top += 2;
        }
        let sessions = matches!(self.page, Page::Sessions);
        let reserved = if sessions { 2 } else { 0 };
        self.area = Rect::new(area.x, top, area.width, bottom - top - reserved);
        if self.rows.is_empty() {
            let empty = if sessions {
                "No saved chats on this host."
            } else if self.field.text().is_empty() {
                "No SSH aliases found."
            } else {
                "Enter a valid SSH host."
            };
            buf.set_stringn(area.x, top, empty, width, muted);
            return (None, "Back");
        }
        self.draw_rows(buf, theme, area.y);
        match &self.page {
            Page::Menu => (Some("Select"), "Close"),
            Page::Host { verb, .. } => (
                Some(match verb.as_str() {
                    "new" | "portal" => "Next",
                    "login" => "Sign in",
                    "check" | "install" => "Check",
                    _ => "List chats",
                }),
                "Back",
            ),
            Page::Sessions => (Some("Resume"), "Back"),
            Page::Folder { .. } => unreachable!(),
        }
    }

    /// Purpose: Scroll the selected row into view and show details if space permits.
    /// Input: The list bounds and title row. Output: The list and its position.
    fn draw_rows(&mut self, buf: &mut Buffer, theme: &Theme, title_y: u16) {
        let width = self.area.width as usize;
        let muted = Style::default().fg(theme.text_secondary);
        let accent = Style::default()
            .fg(theme.accent_user)
            .add_modifier(Modifier::BOLD);
        let sessions = matches!(self.page, Page::Sessions);
        let items = self.rows.iter().map(|row| {
            let mut spans = vec![Span::raw(truncate_str(&row.label, width - 3))];
            if !sessions && width > 43 && row.label.len() <= 20 {
                spans.push(Span::styled(" ".repeat(22 - row.label.len()), muted));
                spans.push(Span::styled(truncate_str(&row.detail, width - 25), muted));
            }
            Line::from(spans)
        });
        let list = List::new(items)
            .highlight_symbol(" › ")
            .highlight_style(accent.bg(theme.bg_highlight));
        StatefulWidget::render(list, self.area, buf, &mut self.state);
        if self.rows.len() > self.area.height as usize {
            let index = self.state.selected().unwrap_or(0) + 1;
            let count = format!("{index} / {}", self.rows.len());
            if self.title.len() + count.len() + 1 < width {
                buf.set_string(
                    self.area.right() - count.len() as u16,
                    title_y,
                    count,
                    muted,
                );
            }
        }
        if sessions && let Some(row) = self.selected() {
            Paragraph::new(row.detail.as_str())
                .style(muted)
                .wrap(Wrap { trim: false })
                .render(
                    Rect::new(self.area.x, self.area.bottom(), self.area.width, 2),
                    buf,
                );
        }
    }

    /// Purpose: Show the full destination before the user can send a conversation.
    /// Input: The operation, selected host and current terminal bounds.
    /// Output: A folder field and an explicit action if the details fit.
    fn draw_folder(
        buf: &mut Buffer,
        area: Rect,
        theme: &Theme,
        verb: &str,
        host: &str,
        field: &LineEditor,
        tabs: &mut Tabs,
    ) -> (Option<&'static str>, &'static str) {
        *tabs = Tabs::default();
        let muted = Style::default().fg(theme.text_secondary);
        let width = area.width as usize;
        // Host names contain ASCII only. Wrap long aliases without a hidden suffix.
        let lines = host.len().div_ceil(width) as u16;
        if area.height < lines + 7 {
            buf.set_stringn(
                area.x,
                area.y + 2,
                "Resize to see the destination",
                width,
                muted,
            );
            return (None, "Back");
        }
        let mut y = area.y + 1;
        for start in (0..host.len()).step_by(width) {
            buf.set_stringn(
                area.x,
                y,
                &host[start..],
                width,
                Style::default().add_modifier(Modifier::BOLD),
            );
            y += 1;
        }
        Self::draw_field(field, buf, area, y + 1, " Folder  ", theme);
        let hint = if width >= 49 {
            "Use an existing folder or leave blank for home."
        } else {
            "Leave blank for home."
        };
        buf.set_stringn(area.x, y + 2, hint, width, muted);
        if y + 3 < area.bottom() - 3 {
            tabs.draw(buf, Rect::new(area.x, y + 3, area.width, 1), theme, None);
        }
        let (action, note) = if verb == "portal" {
            (
                "Copy & connect",
                "Copies chat and tool output.\nFiles stay here.\nUse /ssh local to return.",
            )
        } else {
            (
                "Connect",
                "Opens a new tab. Prompts and commands run on the host.",
            )
        };
        let note_y = area.bottom() - 3;
        Paragraph::new(note)
            .wrap(Wrap { trim: true })
            .render(Rect::new(area.x, note_y, area.width, 3), buf);
        (Some(action), "Back")
    }

    fn draw_field(
        field: &LineEditor,
        buf: &mut Buffer,
        area: Rect,
        y: u16,
        label: &str,
        theme: &Theme,
    ) {
        buf.set_style(
            Rect::new(area.x, y, area.width, 1),
            Style::default().bg(theme.bg_dark),
        );
        render_line_editor_search_bar_with_label(
            buf,
            area.x,
            y,
            area.width,
            theme,
            label,
            field,
            true,
            false,
            Some(theme.bg_dark),
        );
    }

    fn new(page: Page, title: String, hint: &str) -> Self {
        Self {
            page,
            title,
            hint: hint.into(),
            field: LineEditor::default(),
            rows: Vec::new(),
            state: ListState::default().with_selected(Some(0)),
            area: Rect::default(),
            tabs: Tabs::default(),
            browser: None,
        }
    }

    fn add(&mut self, value: &str, label: &str, detail: &str) {
        self.rows.push(Row {
            value: value.into(),
            label: label.into(),
            detail: detail.into(),
        });
    }

    fn selected(&self) -> Option<&Row> {
        self.rows.get(self.state.selected()?)
    }

    fn move_by(&mut self, delta: isize) -> bool {
        if self.rows.is_empty() {
            return false;
        }
        let index = self
            .state
            .selected()
            .unwrap_or(0)
            .saturating_add_signed(delta);
        self.state.select(Some(index.min(self.rows.len() - 1)));
        true
    }

    /// Purpose: Allow an exact destination even if it is a prefix of an alias.
    /// Input: The host field. Output: Valid SSH destinations only.
    fn filter_hosts(&mut self) {
        let Page::Host { aliases, .. } = &self.page else {
            return;
        };
        let query = self.field.text().trim();
        let lower = query.to_ascii_lowercase();
        self.state = ListState::default().with_selected(Some(0));
        self.rows.clear();
        for alias in aliases {
            if alias == "local" || !alias.to_ascii_lowercase().contains(&lower) {
                continue;
            }
            self.rows.push(Row {
                value: alias.clone(),
                label: alias.clone(),
                detail: "SSH alias".into(),
            });
        }
        if query != "local" && crate::ssh::validate_host(query).is_ok() {
            if let Some(exact) = self.rows.iter().position(|row| row.value == query) {
                self.rows.swap(0, exact);
            } else {
                self.rows.insert(
                    0,
                    Row {
                        value: query.into(),
                        label: query.into(),
                        detail: "Use this host".into(),
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::app_view::ActiveView;
    use crate::app::ssh_setup::{SshSetup, Stage};
    use crossterm::event::{KeyEvent, KeyModifiers};

    fn hosts() -> Picker {
        let page = Page::Host {
            verb: "portal".into(),
            aliases: vec!["studio-dev".into(), "studio".into()],
        };
        Picker::new(page, "Continue this chat".into(), "")
    }

    #[test]
    fn ssh_typed_host_takes_priority_over_similar_aliases() {
        let mut picker = hosts();
        assert!(picker.input(&Event::Paste("stu".into())));
        assert_eq!(picker.selected().unwrap().value, "stu");
        assert!(picker.input(&Event::Paste("dio".into())));
        assert_eq!(picker.selected().unwrap().value, "studio");
        assert_eq!(picker.rows.len(), 2);
        assert!(picker.move_by(1));
        assert_eq!(picker.selected().unwrap().value, "studio-dev");
    }

    #[test]
    fn ssh_host_and_enter_in_one_frame_open_the_folder_without_a_copy() {
        let mut setup = SshSetup::new(ActiveView::Welcome, Stage::Pick(hosts(), None));
        let area = Rect::new(0, 0, 70, 15);
        setup.draw(&mut Buffer::empty(area), area);
        let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        setup.input(&Event::Paste("studio".into()));
        assert!(matches!(setup.input(&enter), Some(Choice::Changed)));
        assert!(setup.input(&enter).is_none());
        setup.draw(&mut Buffer::empty(area), area);
        assert!(matches!(setup.input(&enter), Some(Choice::Run(args)) if args == "portal studio"));
    }

    #[test]
    fn ssh_compact_panel_discloses_the_copy_and_blocks_hidden_buttons() {
        let mut picker = hosts();
        picker.input(&Event::Paste("studio".into()));
        assert!(matches!(picker.accept(), Choice::Changed));
        let mut setup = SshSetup::new(ActiveView::Welcome, Stage::Pick(picker, None));
        let area = Rect::new(0, 0, 34, setup.height());
        let mut buf = Buffer::empty(area);
        setup.draw(&mut buf, area);
        let text: String = buf.content.iter().map(|cell| cell.symbol()).collect();
        for phrase in [
            "studio",
            "tool output",
            "Files stay here",
            "/ssh local",
            "Copy & connect",
        ] {
            assert!(text.contains(phrase), "{text}");
        }
        let small = Rect::new(0, 0, 34, 12);
        setup.draw(&mut Buffer::empty(small), small);
        let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(setup.input(&enter).is_none());
        setup.draw(&mut buf, area);
        assert!(matches!(setup.input(&enter), Some(Choice::Run(args)) if args == "portal studio"));
    }
}
