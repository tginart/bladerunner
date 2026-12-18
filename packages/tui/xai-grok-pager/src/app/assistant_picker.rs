//! Purpose: Show the same assistant list over Home and over a chat.
//! Input: The local registry and terminal events.
//! Output: A role change or an explicit request to open a chat.

use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, List, ListState, StatefulWidget, Widget};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;
use xai_grok_shell::assistant::Assistant;

use super::actions::Action;
use super::app_view::InputOutcome;
use crate::theme::Theme;

const MAX_ROWS: usize = 10;

/// Purpose: Bind each action to the name that the user saw.
/// Input: Active profiles in registry order.
/// Output: A scrollable, single-choice list with a separate chat action.
#[derive(Default)]
pub struct AssistantPicker {
    rows: Vec<Row>,
    updated: Option<Instant>,
    state: ListState,
    list_area: Rect,
    buttons: Vec<(Rect, KeyCode)>,
    pub(super) error: Option<String>,
}

struct Row {
    name: String,
    status: String,
    chief: bool,
}

impl AssistantPicker {
    /// Purpose: Keep the cursor on the same person after a role change.
    /// Input: The latest registry. Output: Active rows and a valid cursor.
    pub(super) fn update(&mut self, profiles: Vec<Assistant>) {
        let selected = self.selected().map(|row| row.name.clone());
        self.rows = profiles
            .into_iter()
            .filter(|a| a.active)
            .map(|a| Row {
                status: a.status(),
                name: a.name,
                chief: a.chief,
            })
            .collect();
        let index = self
            .rows
            .iter()
            .position(|r| Some(&r.name) == selected.as_ref())
            .or_else(|| self.rows.iter().position(|r| r.chief))
            .or_else(|| (!self.rows.is_empty()).then_some(0));
        self.state.select(index);
        self.error = None;
        self.updated = Some(Instant::now());
    }

    pub fn height(&self) -> u16 {
        self.rows.len().clamp(2, MAX_ROWS) as u16 + 6
    }

    /// Purpose: Fit the list to the terminal without a screen mode change.
    /// Input: The current viewport. Output: A centered panel and its mouse targets.
    pub fn draw(&mut self, buf: &mut Buffer, area: Rect) {
        if self.error.is_none()
            && self
                .updated
                .is_some_and(|time| time.elapsed() >= Duration::from_secs(3))
        {
            match xai_grok_shell::assistant::list() {
                Ok(profiles) => self.update(profiles),
                Err(error) => self.error = Some(error.to_string()),
            }
        }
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
            .border_type(ratatui::widgets::BorderType::Rounded)
            .style(Style::default().bg(theme.bg_base).fg(theme.text_primary))
            .border_style(Style::default().fg(theme.gray_dim));
        let inner = border.inner(panel);
        border.render(panel, buf);
        let accent = Style::default()
            .fg(theme.accent_user)
            .add_modifier(Modifier::BOLD);
        let muted = Style::default().fg(theme.gray);
        self.list_area = Rect::default();
        self.buttons.clear();
        if inner.is_empty() {
            return;
        }
        let count = self.rows.len();
        let title = if count > inner.height.saturating_sub(4) as usize {
            format!(
                "  Assistants    {} / {count}",
                self.state.selected().unwrap_or(0) + 1
            )
        } else {
            "  Assistants".to_owned()
        };
        buf.set_stringn(inner.x, inner.y, title, inner.width as usize, accent);
        let pad = u16::from(inner.height >= 6);
        let rows = Rect::new(
            inner.x,
            inner.y + 1 + pad,
            inner.width,
            inner.height.saturating_sub(2 + 2 * pad),
        );
        self.list_area = rows;
        if count == 0 {
            for (i, text) in [
                "  No assistants yet.",
                "  Use /promote NAME in a saved chat.",
            ]
            .iter()
            .enumerate()
            .take(rows.height as usize)
            {
                buf.set_stringn(rows.x, rows.y + i as u16, text, rows.width as usize, muted);
            }
        } else {
            let items = self.rows.iter().map(|row| row.line(rows.width, &theme));
            let list = List::new(items).highlight_symbol(" › ").highlight_style(
                Style::default()
                    .bg(theme.bg_highlight)
                    .add_modifier(Modifier::BOLD),
            );
            StatefulWidget::render(list, rows, buf, &mut self.state);
        }
        self.draw_shortcuts(buf, inner, &theme);
    }

    /// Purpose: Give each visible command a mouse target.
    /// Input: The panel width and the available actions. Output: A row of shortcuts.
    fn draw_shortcuts(&mut self, buf: &mut Buffer, inner: Rect, theme: &Theme) {
        let accent = Style::default()
            .fg(theme.accent_user)
            .add_modifier(Modifier::BOLD);
        let y = inner.bottom() - 1;
        if let Some(error) = &self.error {
            buf.set_stringn(
                inner.x,
                y,
                error,
                inner.width as usize,
                Style::default().fg(theme.accent_error),
            );
            return;
        }
        let mut x = inner.x + 2;
        let compact = inner.width < 55;
        let hints = [
            ("↑↓", "move", KeyCode::Null),
            (
                "enter",
                if compact { "chief" } else { "make Chief" },
                KeyCode::Enter,
            ),
            ("o", "open", KeyCode::Char('o')),
            ("esc", "close", KeyCode::Esc),
        ];
        for (key, label, code) in hints {
            if (self.rows.is_empty() && code != KeyCode::Esc) || (compact && code == KeyCode::Null)
            {
                continue;
            }
            let text = Line::from(vec![
                Span::styled(key, accent),
                Span::styled(
                    format!(" {label}"),
                    Style::default().fg(theme.text_secondary),
                ),
            ]);
            let length = (text.width() as u16).min(inner.right().saturating_sub(x));
            if length == 0 {
                break;
            }
            buf.set_line(x, y, &text, length);
            self.buttons.push((Rect::new(x, y, length, 1), code));
            x += length + if compact { 2 } else { 4 };
        }
    }

    fn selected(&self) -> Option<&Row> {
        self.rows.get(self.state.selected()?)
    }

    /// Purpose: Keep navigation separate from a change of role.
    /// Input: A terminal event. Output: One action or a local cursor change.
    pub(super) fn input(&mut self, ev: &Event) -> InputOutcome {
        let key = match ev {
            Event::Key(k) if k.kind != KeyEventKind::Release && k.modifiers.is_empty() => k.code,
            Event::Key(k)
                if k.kind != KeyEventKind::Release
                    && (crate::key!('c', CONTROL).matches(k)
                        || crate::key!('a', CONTROL).matches(k)) =>
            {
                KeyCode::Esc
            }
            Event::Mouse(m) => match m.kind {
                MouseEventKind::ScrollUp => KeyCode::Up,
                MouseEventKind::ScrollDown => KeyCode::Down,
                MouseEventKind::Down(MouseButton::Left) => {
                    let point = Position::new(m.column, m.row);
                    if self.list_area.contains(point) {
                        let index = self.state.offset() + (m.row - self.list_area.y) as usize;
                        if index < self.rows.len() {
                            self.state.select(Some(index));
                        }
                        return InputOutcome::Changed;
                    }
                    self.buttons
                        .iter()
                        .find(|(rect, _)| rect.contains(point))
                        .map_or(KeyCode::Esc, |(_, key)| *key)
                }
                _ => return InputOutcome::Unchanged,
            },
            _ => return InputOutcome::Unchanged,
        };
        if key == KeyCode::Esc {
            return InputOutcome::Action(Action::Assistant("close", String::new()));
        }
        let Some(row) = self.selected() else {
            return InputOutcome::Unchanged;
        };
        let index = self.state.selected().unwrap();
        match key {
            KeyCode::Up | KeyCode::Char('k') => self.state.select(Some(index.saturating_sub(1))),
            KeyCode::Down | KeyCode::Char('j') => self
                .state
                .select(Some((index + 1).min(self.rows.len() - 1))),
            KeyCode::Enter if !row.chief => {
                return InputOutcome::Action(Action::Assistant("chief", row.name.clone()));
            }
            KeyCode::Char('o') => {
                return InputOutcome::Action(Action::Assistant("assistants", row.name.clone()));
            }
            _ => return InputOutcome::Unchanged,
        }
        InputOutcome::Changed
    }
}

impl Row {
    /// Purpose: Keep the role visible when a long name needs less space.
    /// Input: Row width and theme. Output: A name, optional badge and status.
    fn line(&self, width: u16, theme: &Theme) -> Line<'static> {
        use crate::render::line_utils::truncate_str;
        let role = if !self.chief {
            ""
        } else if width < 32 {
            "  ◆ Chief"
        } else {
            "  ◆ Chief of Staff"
        };
        let available = (width as usize).saturating_sub(5 + role.width());
        let name = truncate_str(
            &self.name,
            available.saturating_sub(if width >= 40 { 10 } else { 0 }),
        );
        let space = available.saturating_sub(name.width());
        let mut spans = vec![
            Span::raw(name),
            Span::styled(
                role,
                Style::default()
                    .fg(theme.command)
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        if width >= 40 {
            let status = truncate_str(&self.status, space.saturating_sub(1));
            let color = if self.status == "Online" {
                theme.accent_success
            } else {
                theme.gray_bright
            };
            spans.push(Span::styled(
                format!("{status:>space$}"),
                Style::default().fg(color),
            ));
        }
        Line::from(spans)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, KeyModifiers};

    fn profile(name: &str, chief: bool) -> Assistant {
        Assistant {
            id: name.into(),
            name: name.into(),
            original: "/missing".into(),
            cwd: "/missing".into(),
            active: true,
            chief,
            yolo: false,
            auto: false,
            generation: 1,
            previous_mode: None,
        }
    }

    fn press(key: KeyCode) -> Event {
        Event::Key(KeyEvent::new(key, KeyModifiers::NONE))
    }

    #[test]
    fn assistant_picker_separates_navigation_transfer_and_open() {
        let mut picker = AssistantPicker::default();
        let mut retired = profile("Retired", false);
        retired.active = false;
        picker.update(vec![profile("Ada", true), retired, profile("Jules", false)]);
        assert_eq!(picker.rows.len(), 2);
        assert!(matches!(
            picker.input(&press(KeyCode::Enter)),
            InputOutcome::Unchanged
        ));
        assert!(matches!(
            picker.input(&press(KeyCode::Down)),
            InputOutcome::Changed
        ));
        assert!(matches!(picker.input(&press(KeyCode::Enter)),
            InputOutcome::Action(Action::Assistant("chief", name)) if name == "Jules"));
        picker.update(vec![profile("Jules", true), profile("Ada", false)]);
        assert!(matches!(picker.input(&press(KeyCode::Char('o'))),
            InputOutcome::Action(Action::Assistant("assistants", name)) if name == "Jules"));
        assert!(matches!(
            picker.input(&press(KeyCode::Esc)),
            InputOutcome::Action(Action::Assistant("close", _))
        ));
    }

    #[test]
    fn assistant_picker_scrolls_and_handles_empty_and_small_windows() {
        let mut picker = AssistantPicker::default();
        for rect in [Rect::new(0, 0, 12, 3), Rect::new(0, 0, 66, 10)] {
            let mut buf = Buffer::empty(rect);
            picker.draw(&mut buf, rect);
            assert!(matches!(
                picker.input(&press(KeyCode::Enter)),
                InputOutcome::Unchanged
            ));
        }
        picker.update(
            (0..20)
                .map(|id| profile(&format!("Agent{id}"), id == 19))
                .collect(),
        );
        let rect = Rect::new(0, 0, 66, 16);
        let mut buf = Buffer::empty(rect);
        picker.draw(&mut buf, rect);
        assert!(picker.state.offset() > 0);
        let text = buf
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(text.contains("Agent19"));
        assert_eq!(text.matches("Chief of Staff").count(), 1);
    }
}
