//! Purpose: Show SSH setup consent and background transfers in the local terminal.
//! Input: The original request, the host probe, and terminal events.
//! Output: One setup decision or progress that the user can hide.

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Widget, Wrap};

use super::app_view::ActiveView;
use crate::ssh::{Operation, Progress, Request, Setup, Source};
use crate::theme::Theme;
use crate::views::turn_status::SPINNER_DIVISOR;

/// Purpose: Bind the visible action to the original host, folder, and session.
/// Input: A request and its stage. Output: An approval or a view of the transfer.
pub struct SshSetup {
    pub(super) origin: ActiveView,
    pub(super) request: Request,
    pub(super) stage: Stage,
    tick: u64,
    accept: Rect,
    dismiss: Rect,
}

pub(super) enum Stage {
    Confirm(Setup),
    Busy(Progress),
}

pub(super) enum Choice {
    Accept,
    Dismiss,
}

impl SshSetup {
    pub(super) fn new(origin: ActiveView, request: Request, stage: Stage) -> Self {
        Self {
            origin,
            request,
            stage,
            tick: 0,
            accept: Rect::default(),
            dismiss: Rect::default(),
        }
    }

    pub(super) fn busy(&self) -> bool {
        matches!(self.stage, Stage::Busy(_))
    }

    pub(super) fn tick(&mut self) -> bool {
        if !self.busy() {
            return false;
        }
        self.tick = self.tick.wrapping_add(1);
        self.tick % SPINNER_DIVISOR == 0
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
                (KeyCode::Enter, KeyModifiers::NONE) if !self.busy() && !self.accept.is_empty() => {
                    Some(Choice::Accept)
                }
                _ => None,
            },
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                let pos = Position::new(mouse.column, mouse.row);
                if !self.busy() && self.accept.contains(pos) {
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
        let top = inner.y + 1 + u16::from(inner.height >= 7);
        let body = Rect::new(x, top, w, y - top);
        let mut left = x;
        let label = match &self.stage {
            Stage::Busy(progress) => {
                self.draw_progress(buf, inner, body, *progress, &theme);
                " Hide Esc "
            }
            Stage::Confirm(setup) => {
                buf.set_stringn(
                    x,
                    inner.y,
                    format!("SSH backend on {host}"),
                    w as usize,
                    accent,
                );
                let reason = match &setup.installed {
                    Some(version) => format!("Bladerunner {version} needs an SSH backend update."),
                    None => "Bladerunner is not installed.".to_owned(),
                };
                let source = match setup.source {
                    Source::Local => "Copy this build",
                    Source::Release => "Download a release on the host",
                };
                let detail = format!(
                    "{reason}\n{source} for SSH sessions.\nYour regular CLI stays unchanged."
                );
                Paragraph::new(detail)
                    .wrap(Wrap { trim: true })
                    .render(body, buf);
                let verb = if setup.installed.is_some() {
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
                " Cancel Esc "
            }
        };
        self.dismiss = Rect::new(left, y, label.len() as u16, 1);
        buf.set_string(
            left,
            y,
            label,
            Style::default().fg(theme.text_secondary).bg(theme.bg_dark),
        );
    }

    /// Purpose: Show transfer counts only when the sender knows the exact size.
    /// Input: The current stage and popup bounds. Output: A progress bar or a spinner.
    fn draw_progress(
        &self,
        buf: &mut Buffer,
        inner: Rect,
        body: Rect,
        progress: Progress,
        theme: &Theme,
    ) {
        let host = &self.request.host;
        let title = match self.request.operation {
            Operation::Portal(_) => format!("Session to {host}"),
            Operation::Return(_) => format!("Session from {host}"),
            _ => format!("SSH backend on {host}"),
        };
        let accent = Style::default()
            .fg(theme.accent_user)
            .add_modifier(Modifier::BOLD);
        let width = body.width as usize;
        buf.set_stringn(body.x, inner.y, title, width, accent);
        let frames = crate::glyphs::braille_spinner_frames();
        let frame = frames[(self.tick / SPINNER_DIVISOR) as usize % frames.len()];
        let (status, fraction) = match progress {
            Progress::Checking => ("Checking SSH…".into(), None),
            Progress::Downloading => ("Downloading the release…".into(), None),
            Progress::Installing(100) => ("Verifying the SSH backend…".into(), None),
            Progress::Installing(p) => (
                format!("Copying Bladerunner…  {p}%"),
                Some(p as f32 / 100.0),
            ),
            Progress::Preparing => ("Preparing the conversation…".into(), None),
            Progress::Copying { copied, total } => {
                let percent = copied.saturating_mul(100) / total;
                let (unit, scale) = if total >= 1024 * 1024 {
                    ("MiB", 1048576.0)
                } else if total >= 1024 {
                    ("KiB", 1024.0)
                } else {
                    ("B", 1.0)
                };
                let counts = format!(
                    "{:.1} / {:.1} {unit}",
                    copied as f64 / scale,
                    total as f64 / scale
                );
                let status = if copied == total {
                    "Saving the conversation…".to_owned()
                } else if width >= 26 + counts.len() {
                    format!("Copying session…  {percent}%  ·  {counts}")
                } else {
                    format!("{percent}%  {counts}")
                };
                (status, Some(copied as f32 / total as f32))
            }
            Progress::Opening => ("Opening the session…".into(), Some(1.0)),
        };
        buf.set_string(body.x, body.y, frame, accent);
        buf.set_stringn(
            body.x + 2,
            body.y,
            status,
            width - 2,
            Style::default().fg(theme.text_primary),
        );
        if let Some(fraction) = fraction {
            crate::views::progress_bar::render_progress_bar(
                buf,
                body.x,
                body.y + 1,
                body.width,
                fraction,
                theme.accent_user,
                theme.bg_highlight,
            );
        }
        if body.height >= 3 {
            let note = if matches!(
                self.request.operation,
                Operation::Portal(_) | Operation::Return(_)
            ) {
                "This tab will switch when the copy is ready."
            } else {
                "The original command will resume automatically."
            };
            if note.len() <= width {
                buf.set_string(
                    body.x,
                    body.bottom() - 1,
                    note,
                    Style::default().fg(theme.text_secondary),
                );
            }
        }
    }
}
