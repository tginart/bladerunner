//! Purpose: Guide SSH actions, setup consent and transfers in the local terminal.
//! Input: The original request, the host probe, and terminal events.
//! Output: One user decision or progress that the user can hide.

mod browser;
mod picker;
pub(super) use picker::Picker;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Widget, Wrap};

use super::app_view::ActiveView;
use crate::ssh::credentials::{Prompt, Remedy};
use crate::ssh::{Operation, Progress, Request, Setup, Source};
use crate::theme::Theme;
use crate::views::turn_status::SPINNER_DIVISOR;

/// Purpose: Bind the visible action to the original host, folder, and session.
/// Input: A request and its stage. Output: An approval or a view of the transfer.
pub struct SshSetup {
    pub(super) origin: ActiveView,
    pub(super) stage: Stage,
    tick: u64,
    accept: Rect,
    dismiss: Rect,
    copy_key: Rect,
}

pub(super) enum Stage {
    Pick(Picker, Option<String>),
    Confirm(Request, Setup),
    Credentials(Request, Prompt),
    Busy(Request, Progress),
    Failed(Request, Progress, String),
}

pub(super) enum Choice {
    Changed,
    Run(String),
    Accept,
    CopyKey,
    Dismiss,
}

impl SshSetup {
    pub(super) fn new(origin: ActiveView, stage: Stage) -> Self {
        Self {
            origin,
            stage,
            tick: 0,
            accept: Rect::default(),
            dismiss: Rect::default(),
            copy_key: Rect::default(),
        }
    }

    pub(super) fn busy(&self) -> bool {
        matches!(self.stage, Stage::Busy(..))
            || matches!(&self.stage, Stage::Pick(picker, _) if picker.loading())
    }

    pub(super) fn tick(&mut self) -> bool {
        if let Stage::Pick(picker, _) = &mut self.stage {
            return picker.poll();
        }
        if !self.busy() {
            return false;
        }
        self.tick = self.tick.wrapping_add(1);
        self.tick % SPINNER_DIVISOR == 0
    }

    pub fn height(&self) -> u16 {
        match &self.stage {
            Stage::Pick(picker, _) => picker.height(),
            Stage::Failed(..) => 11,
            Stage::Credentials(..) => 15,
            _ => 9,
        }
    }

    /// Purpose: Ignore hidden buttons, repeated submit keys and input for the chat.
    /// Input: A key or mouse event. Output: A decision for the current panel.
    pub(super) fn input(&mut self, event: &Event) -> Option<Choice> {
        let action = match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => match (key.code, key.modifiers) {
                (KeyCode::Char('c'), KeyModifiers::CONTROL) => return Some(Choice::Dismiss),
                (KeyCode::Esc, _) => Some(Choice::Dismiss),
                (KeyCode::Char('C'), mods)
                    if (mods - KeyModifiers::SHIFT).is_empty() && !self.copy_key.is_empty() =>
                {
                    Some(Choice::CopyKey)
                }
                (KeyCode::Enter, KeyModifiers::NONE) if self.can_submit() => Some(Choice::Accept),
                _ => None,
            },
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                let pos = Position::new(mouse.column, mouse.row);
                if self.copy_key.contains(pos) {
                    Some(Choice::CopyKey)
                } else if self.accept.contains(pos) {
                    Some(Choice::Accept)
                } else if self.dismiss.contains(pos) {
                    Some(Choice::Dismiss)
                } else {
                    None
                }
            }
            _ => None,
        };
        let Stage::Pick(picker, _) = &mut self.stage else {
            return action;
        };
        match action {
            Some(Choice::Accept) => {
                self.accept = Rect::default();
                self.dismiss = Rect::default();
                Some(picker.accept())
            }
            Some(Choice::Dismiss) => {
                self.accept = Rect::default();
                self.dismiss = Rect::default();
                Some(picker.back())
            }
            _ => picker.input(event).then_some(Choice::Changed),
        }
    }

    // Host text and Enter can arrive in one frame, before the first match renders.
    // Confirmation and transfer actions still require a visible button.
    fn can_submit(&self) -> bool {
        !self.accept.is_empty()
            || (!self.dismiss.is_empty()
                && matches!(&self.stage, Stage::Pick(picker, _) if picker.has_typed_host()))
    }

    /// Purpose: Keep the action and its mouse target together at all terminal sizes.
    /// Input: The current viewport. Output: A confirmation or progress panel.
    pub fn draw(&mut self, buf: &mut Buffer, area: Rect) {
        self.copy_key = Rect::default();
        self.accept = Rect::default();
        self.dismiss = Rect::default();
        let theme = Theme::current();
        let width = match &self.stage {
            Stage::Pick(picker, _) if picker.browsing() => area.width.min(90),
            _ => area.width.min(70),
        };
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
        let min_height = match self.stage {
            Stage::Pick(..) => 10,
            Stage::Credentials(..) => 8,
            Stage::Confirm(..) | Stage::Failed(..) => 7,
            Stage::Busy(..) => 4,
        };
        if inner.width < 32 || inner.height < min_height {
            Paragraph::new("Resize or Esc to close")
                .style(accent)
                .render(inner, buf);
            return;
        }
        let x = inner.x + 1;
        let w = inner.width - 2;
        let y = inner.bottom() - 1;
        let top = inner.y + 1 + u16::from(inner.height >= 7);
        let body = Rect::new(x, top, w, y - top);
        let (action, cancel) = match &mut self.stage {
            Stage::Pick(picker, _) => {
                let content = Rect::new(x, inner.y + 1, w, inner.height - 3);
                picker.draw(buf, content, &theme)
            }
            Stage::Busy(request, progress) => {
                Self::draw_progress(buf, inner, body, request, *progress, self.tick, &theme);
                (None, "Hide")
            }
            Stage::Credentials(request, prompt) => {
                let mut foundry = String::new();
                let (title, note, action) = match &prompt.action {
                    Remedy::Copy(consent) if consent.scope.starts_with("foundry/") => {
                        foundry = format!(
                            "\nFoundry  {}",
                            consent.scope.trim_start_matches("foundry/")
                        );
                        (
                            "Missing Foundry personal token",
                            "Copy this personal token via SCP? The host will save it for future chats. Only copy to a host you trust.",
                            "Recheck",
                        )
                    }
                    Remedy::Copy(_) => (
                        "Missing provider key",
                        "Copy this provider’s API key via SCP? The host will save it for future chats. Only copy to a host you trust.\nOr configure /providers there and recheck.",
                        "Recheck",
                    ),
                    Remedy::CodexLogin(_) => (
                        "Sign in to Codex on the host",
                        "Open device login on the host. Follow the browser instructions, then recheck here. Your local sign-in stays on this computer.",
                        "Sign in",
                    ),
                    Remedy::SignIn => (
                        "Model sign-in required",
                        if prompt.model.starts_with("openai-codex/") {
                            "Recheck the host after device login to continue this chat."
                        } else if prompt.model.starts_with("palantir-aip/") {
                            "Check the Foundry hostname and run bladerunner login --palantir-aip on the host. Then recheck here."
                        } else {
                            "Configure this model with /providers or sign in on the host, then recheck."
                        },
                        "Recheck",
                    ),
                    Remedy::Unverified => (
                        "Cannot verify model access",
                        "Update the host or check /model there. You can continue with the host’s credentials. No key will be copied.",
                        "Continue",
                    ),
                };
                buf.set_stringn(x, inner.y, title, w as usize, accent);
                let text = format!(
                    "Host   {}\nModel  {}{foundry}\n\n{note}",
                    request.host, prompt.model
                );
                let lines = textwrap::fill(&text, w as usize);
                if lines.lines().count() > body.height as usize {
                    buf.set_stringn(
                        x,
                        body.y,
                        "Resize to see model and host",
                        w as usize,
                        accent,
                    );
                    (None, "Cancel")
                } else {
                    Paragraph::new(lines).render(body, buf);
                    (Some(action), "Cancel")
                }
            }
            Stage::Failed(request, progress, message) => {
                let (title, action) = match progress {
                    Progress::Opening(_) if matches!(request.operation, Operation::Return(_)) => {
                        ("Chat saved locally".to_owned(), "Open copy")
                    }
                    Progress::Opening(_) => {
                        (format!("Chat saved on {}", request.host), "Open copy")
                    }
                    _ => (format!("SSH failed  ·  {}", request.host), "Retry"),
                };
                buf.set_stringn(x, inner.y, title, w as usize, accent.fg(theme.accent_error));
                Paragraph::new(message.as_str())
                    .wrap(Wrap { trim: true })
                    .render(body, buf);
                (Some(action), "Close")
            }
            Stage::Confirm(request, setup) => {
                let host = &request.host;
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
                let retry =
                    !matches!(request.operation, Operation::Check | Operation::Install) && w >= 36;
                let label = match (setup.installed.is_some(), retry) {
                    (true, true) => "Update & retry",
                    (true, false) => "Update",
                    (false, true) => "Install & retry",
                    (false, false) => "Install",
                };
                (Some(label), "Cancel")
            }
        };
        let mut left = x;
        if action.is_some()
            && matches!(
                &self.stage,
                Stage::Credentials(
                    _,
                    Prompt {
                        action: Remedy::Copy(_),
                        ..
                    }
                )
            )
        {
            let copy = " Copy key via SCP  Shift+C ";
            let len = copy.len() as u16;
            if w >= len + 26 {
                self.copy_key = Rect::new(x + w - len, y, len, 1);
                buf.set_string(self.copy_key.x, y, copy, accent.bg(theme.bg_dark));
            } else {
                buf.set_stringn(
                    x,
                    inner.y + 1,
                    "Widen to enable SCP",
                    w as usize,
                    Style::default().fg(theme.text_secondary),
                );
            }
        }
        if let Some(action) = action {
            let label = format!(" {action} ↵ ");
            let len = unicode_width::UnicodeWidthStr::width(label.as_str()) as u16;
            self.accept = Rect::new(left, y, len, 1);
            buf.set_string(left, y, label, accent.bg(theme.bg_highlight));
            left += len + 1;
        }
        let label = format!(" {cancel} Esc ");
        self.dismiss = Rect::new(left, y, label.len() as u16, 1);
        buf.set_string(
            left,
            y,
            label,
            Style::default().fg(theme.text_secondary).bg(theme.bg_dark),
        );
        if let Stage::Pick(picker, _) = &self.stage
            && let Some(hint) = picker.navigation()
            && self.dismiss.right() + 14 < x + w
        {
            buf.set_string(x + w - 12, y, hint, Style::default().fg(theme.gray));
        }
    }

    /// Purpose: Show transfer counts only when the sender knows the exact size.
    /// Input: The current stage and popup bounds. Output: A progress bar or a spinner.
    fn draw_progress(
        buf: &mut Buffer,
        inner: Rect,
        body: Rect,
        request: &Request,
        progress: Progress,
        tick: u64,
        theme: &Theme,
    ) {
        let host = &request.host;
        let title = match request.operation {
            Operation::Portal(_) => format!("Session to {host}"),
            Operation::Return(_) => format!("Session from {host}"),
            Operation::New => format!("New chat on {host}"),
            Operation::Resume(_) => format!("Resume chat on {host}"),
            Operation::List => format!("Recent chats on {host}"),
            Operation::Login => format!("Sign in on {host}"),
            _ => format!("SSH backend on {host}"),
        };
        let accent = Style::default()
            .fg(theme.accent_user)
            .add_modifier(Modifier::BOLD);
        let width = body.width as usize;
        buf.set_stringn(body.x, inner.y, title, width, accent);
        let frames = crate::glyphs::braille_spinner_frames();
        let frame = frames[(tick / SPINNER_DIVISOR) as usize % frames.len()];
        let (status, fraction) = match progress {
            Progress::Checking => ("Checking SSH…".into(), None),
            Progress::CheckingModel => ("Checking model access…".into(), None),
            Progress::CopyingKey => ("Copying the provider key via SCP…".into(), None),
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
            Progress::Opening(_) => ("Opening the session…".into(), Some(1.0)),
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
                request.operation,
                Operation::Portal(_) | Operation::Return(_)
            ) {
                "This tab will switch when the copy is ready."
            } else if request.approved.is_some() {
                "The original command will resume automatically."
            } else {
                "You can hide this panel while SSH connects."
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
