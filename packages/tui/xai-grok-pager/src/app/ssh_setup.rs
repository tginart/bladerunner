//! Purpose: Show the destination and install source before an SSH retry.
//! Input: The original request, the host probe, and terminal events.
//! Output: A single approval or a cancellation in Home and chat.

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Widget, Wrap};

use super::app_view::ActiveView;
use crate::ssh::{Operation, Request, Setup, Source};
use crate::theme::Theme;

/// Purpose: Bind the visible action to the original host, folder, and session.
/// Input: An unapproved request. Output: One retry with that same request.
pub struct SshSetup {
    pub(super) origin: ActiveView,
    pub(super) request: Request,
    pub(super) setup: Setup,
    pub(super) percent: u8,
    accept: Rect,
    dismiss: Rect,
}

pub(super) enum Choice {
    Accept,
    Dismiss,
}

impl SshSetup {
    pub(super) fn new(origin: ActiveView, request: Request, setup: Setup) -> Self {
        Self {
            origin,
            request,
            setup,
            percent: 0,
            accept: Rect::default(),
            dismiss: Rect::default(),
        }
    }

    pub fn height(&self) -> u16 {
        9
    }

    /// Purpose: Ignore input for hidden buttons, repeated keys, and the underlying prompt.
    /// Input: A key or mouse event. Output: A decision for the current panel.
    pub(super) fn input(&self, event: &Event) -> Option<Choice> {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => match (key.code, key.modifiers) {
                (KeyCode::Esc, _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                    Some(Choice::Dismiss)
                }
                (KeyCode::Enter, KeyModifiers::NONE) if !self.accept.is_empty() => {
                    Some(Choice::Accept)
                }
                _ => None,
            },
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                let pos = Position::new(mouse.column, mouse.row);
                if self.accept.contains(pos) {
                    Some(Choice::Accept)
                } else if self.dismiss.contains(pos) {
                    Some(Choice::Dismiss)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Purpose: Keep the action and its mouse target together at all terminal sizes.
    /// Input: The current viewport. Output: A confirmation or progress panel.
    pub fn draw(&mut self, buf: &mut Buffer, area: Rect) {
        self.accept = Rect::default();
        self.dismiss = Rect::default();
        let theme = Theme::current();
        let width = area.width.min(66);
        let height = area.height.min(self.height());
        let panel = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        crate::render::color::dim_area(buf, area, theme.bg_base, 0.5);
        Clear.render(panel, buf);
        let border = Block::bordered()
            .border_type(BorderType::Rounded)
            .style(Style::default().bg(theme.bg_base).fg(theme.text_primary))
            .border_style(Style::default().fg(theme.gray_dim));
        let inner = border.inner(panel);
        border.render(panel, buf);
        let accent = Style::default()
            .fg(theme.accent_user)
            .add_modifier(Modifier::BOLD);
        if inner.width < 26 || inner.height < 4 {
            Paragraph::new("Resize or Esc to close")
                .style(accent)
                .render(inner, buf);
            return;
        }
        let x = inner.x + 1;
        let w = inner.width - 2;
        let y = inner.bottom() - 1;
        let host = &self.request.host;
        let busy = self.request.approved.is_some();
        let title = format!("SSH backend on {host}");
        buf.set_stringn(x, inner.y, title, w as usize, accent);
        let detail = if busy {
            let status = match (self.setup.source, self.percent) {
                (Source::Release, _) => "Downloading the release…".to_owned(),
                (Source::Local, 100) => "Verifying the SSH backend…".to_owned(),
                (Source::Local, percent) => format!("Copying Bladerunner to {host}…  {percent}%"),
            };
            format!("{status}\nThe original command will resume automatically.")
        } else {
            let reason = match &self.setup.installed {
                Some(version) => format!("Bladerunner {version} lacks SSH v2 support."),
                None => "Bladerunner is not installed.".to_owned(),
            };
            let source = match self.setup.source {
                Source::Local => "Copy this build",
                Source::Release => "Download a release on the host",
            };
            format!("{reason}\n{source} for SSH sessions.\nYour regular CLI stays unchanged.")
        };
        let top = inner.y + 1 + u16::from(inner.height >= 7);
        Paragraph::new(detail)
            .wrap(Wrap { trim: true })
            .render(Rect::new(x, top, w, y - top), buf);
        let mut left = x;
        if !busy {
            let verb = if self.setup.installed.is_some() {
                "Update"
            } else {
                "Install"
            };
            let retry = if matches!(
                self.request.operation,
                Operation::Check | Operation::Install
            ) || w < 36
            {
                ""
            } else {
                " & retry"
            };
            let label = format!(" {verb}{retry} ↵ ");
            let len = unicode_width::UnicodeWidthStr::width(label.as_str()) as u16;
            self.accept = Rect::new(left, y, len, 1);
            buf.set_string(left, y, label, accent.bg(theme.bg_highlight));
            left += len + 1;
        }
        let label = if busy { " Hide Esc " } else { " Cancel Esc " };
        self.dismiss = Rect::new(left, y, label.len() as u16, 1);
        buf.set_string(
            left,
            y,
            label,
            Style::default().fg(theme.text_secondary).bg(theme.bg_dark),
        );
    }
}
