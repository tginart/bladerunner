//! Purpose: Show the latest agent report in a corner or a movable window.
//! Input: Live tool results, a monotonic clock and terminal events.
//! Output: A local overlay. Only the agent can advance the bar.

use std::time::{Duration, Instant};

use agent_client_protocol as acp;
use crossterm::event::{
    Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Modifier, Style},
    widgets::{Block, Clear, Widget},
};
use xai_grok_tools::implementations::grok_build::task_progress::ProgressReport;

use crate::glyphs::sanitize_toast_message;
use crate::theme::Theme;
use crate::views::{goal_detail::format_elapsed, progress_bar::render_progress_bar};

const RESULT_LIFETIME: Duration = Duration::from_secs(8);
const WINDOW_HEIGHT: u16 = 7;

#[derive(Default, PartialEq, Eq)]
enum Display {
    #[default]
    Chip,
    Window,
    Hidden,
}

/// Purpose: Keep the agent's report separate from the user's display choices.
/// Input: The most recent snapshot and the last frame's geometry.
/// Output: The location, visibility and countdown for this session.
#[derive(Default)]
pub(crate) struct TaskProgress {
    latest: Option<Box<(ProgressReport, Instant)>>,
    display: Display,
    bounds: Rect,
    area: Rect,
    origin: Option<Position>,
    drag_offset: Option<u16>,
    painted_eta: Option<u64>,
}

impl TaskProgress {
    /// Purpose: Accept only a complete, successful progress event.
    /// Input: A live ACP update. The caller excludes history and stale turns.
    /// Output: New tasks start small. Updates preserve window position and focus.
    pub fn observe(&mut self, update: &acp::SessionUpdate) {
        let acp::SessionUpdate::ToolCallUpdate(update) = update else {
            return;
        };
        if update.fields.status != Some(acp::ToolCallStatus::Completed) {
            return;
        }
        let Some(raw) = update.fields.raw_output.as_ref() else {
            return;
        };
        if raw.get("type").and_then(|v| v.as_str()) != Some("TaskProgress") {
            return;
        }
        let Ok(report) = serde_json::from_value::<ProgressReport>(raw.clone()) else {
            tracing::warn!("Invalid task progress event");
            return;
        };
        if report.percent > 100 || report.title.trim().is_empty() {
            return;
        }
        if let Some((previous, _)) = self.latest.as_deref()
            && (previous.title != report.title || previous.finished())
        {
            *self = Self::default();
        }
        self.latest = Some(Box::new((report, Instant::now())));
    }

    pub fn on_turn_end(&mut self, reason: Option<&str>) {
        // A successful turn can leave work for a background wake.
        if matches!(
            reason,
            Some("cancelled" | "error" | "rate_limit" | "interrupted")
        ) {
            self.stop();
        }
    }

    pub fn stop(&mut self) {
        if let Some((report, since)) = self.latest.as_deref_mut()
            && !report.finished()
        {
            report.stopped = true;
            report.eta_seconds = None;
            *since = Instant::now();
        }
    }

    pub fn open(&mut self) -> bool {
        if self.latest.is_none() {
            return false;
        }
        self.display = Display::Window;
        true
    }

    pub fn expanded(&self) -> bool {
        self.display == Display::Window && self.area.height == WINDOW_HEIGHT
    }

    pub fn clear_hits(&mut self) {
        self.area = Rect::default();
    }

    pub fn needs_tick(&self) -> bool {
        !self.area.is_empty()
            && (self.painted_eta.is_some_and(|s| s > 0)
                || self.display == Display::Chip
                    && self.latest.as_ref().is_some_and(|r| r.0.finished()))
    }

    pub fn needs_redraw(&self, now: Instant) -> bool {
        self.needs_tick() && (self.expired(now) || self.painted_eta != self.eta(now))
    }

    /// Purpose: Fit the window to the transcript after each resize.
    /// Input: The transcript bounds, terminal buffer and current time.
    /// Output: The rectangle that covers transcript links, if visible.
    pub fn draw(
        &mut self,
        buf: &mut Buffer,
        bounds: Rect,
        theme: &Theme,
        now: Instant,
    ) -> Option<Rect> {
        if bounds.height == 0
            || bounds.width < 12
            || self.display == Display::Hidden
            || self.expired(now)
        {
            return None;
        }
        let (report, _) = self.latest.as_deref()?;
        self.bounds = bounds;
        self.painted_eta = self.eta(now);
        let status = if report.stopped {
            "Stopped".into()
        } else if report.finished() {
            "Done".into()
        } else {
            match self.painted_eta {
                Some(0) => "ETA passed".into(),
                Some(s) if s >= 86_400 => format!("ETA {}d", s.div_ceil(86_400)),
                Some(s) => format!("ETA {}", format_elapsed(s * 1000)),
                None => "ETA —".into(),
            }
        };
        let can_expand = bounds.width >= 30 && bounds.height >= WINDOW_HEIGHT;
        if self.display == Display::Window && can_expand {
            self.area = window_area(bounds, self.origin);
            draw_window(buf, self.area, theme, report, &status);
        } else {
            self.display = Display::Chip;
            self.drag_offset = None;
            let width = bounds.width.min(50);
            self.area = Rect::new(bounds.right() - width, bounds.y, width, 1);
            draw_chip(buf, self.area, theme, report, &status);
        }
        Some(self.area)
    }

    /// Purpose: Keep the chip passive and give the open window local controls.
    /// Input: A terminal event.
    /// Output: True if this overlay owns the event.
    pub fn handle(&mut self, event: &Event) -> bool {
        if self.area.is_empty() {
            return false;
        }
        if let Event::Mouse(mouse) = event {
            return self.handle_mouse(mouse);
        }
        if !self.expanded() {
            return false;
        }
        let Event::Key(key) = event else {
            return matches!(event, Event::Paste(_));
        };
        if key.kind == KeyEventKind::Release || key.modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }
        self.drag_offset = None;
        let mut pos = self.area.as_position();
        match key.code {
            KeyCode::Esc | KeyCode::Char('m') => self.display = Display::Chip,
            KeyCode::Char('x' | 'q') => self.display = Display::Hidden,
            KeyCode::Left => pos.x = pos.x.saturating_sub(1),
            KeyCode::Right => pos.x = pos.x.saturating_add(1),
            KeyCode::Up => pos.y = pos.y.saturating_sub(1),
            KeyCode::Down => pos.y = pos.y.saturating_add(1),
            _ => return true,
        }
        self.move_to(pos);
        true
    }

    /// Purpose: Open the chip or act on the window title bar.
    /// Input: A mouse event and the bounds from the last frame.
    /// Output: Consume clicks on the chip and all mouse events in window mode.
    fn handle_mouse(&mut self, mouse: &MouseEvent) -> bool {
        let pos = Position::new(mouse.column, mouse.row);
        let inside = self.area.contains(pos);
        if !self.expanded() {
            if inside && mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                self.open();
            }
            return inside;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.drag_offset = None;
                if !inside {
                    self.display = Display::Chip;
                } else if pos.y == self.area.y {
                    match self.area.right() - pos.x {
                        2..=4 => self.display = Display::Hidden,
                        6..=8 => self.display = Display::Chip,
                        _ => self.drag_offset = Some(pos.x - self.area.x),
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(offset) = self.drag_offset {
                    self.move_to(Position::new(pos.x.saturating_sub(offset), pos.y));
                }
            }
            MouseEventKind::Up(_) | MouseEventKind::Moved => self.drag_offset = None,
            _ => {}
        }
        true
    }

    fn move_to(&mut self, pos: Position) {
        self.origin = Some(window_area(self.bounds, Some(pos)).as_position());
    }

    fn eta(&self, now: Instant) -> Option<u64> {
        let (report, since) = self.latest.as_deref()?;
        Some(u64::from(report.eta_seconds?).saturating_sub(now.duration_since(*since).as_secs()))
    }

    fn expired(&self, now: Instant) -> bool {
        self.display == Display::Chip
            && self.latest.as_deref().is_some_and(|(r, since)| {
                r.finished() && now.duration_since(*since) >= RESULT_LIFETIME
            })
    }
}

fn window_area(bounds: Rect, origin: Option<Position>) -> Rect {
    let width = bounds.width.min(56);
    let max_x = bounds.right() - width;
    let max_y = bounds.bottom() - WINDOW_HEIGHT;
    let pos = origin.unwrap_or_else(|| {
        Position::new(
            bounds.x + (bounds.width - width) / 2,
            bounds.y + (bounds.height - WINDOW_HEIGHT) / 2,
        )
    });
    Rect::new(
        pos.x.clamp(bounds.x, max_x),
        pos.y.clamp(bounds.y, max_y),
        width,
        WINDOW_HEIGHT,
    )
}

/// Purpose: Reserve space for the percentage even in a narrow terminal.
/// Input: A one-row rectangle, theme, report and time estimate.
/// Output: A clickable bar with a title and ETA where space permits.
fn draw_chip(buf: &mut Buffer, area: Rect, theme: &Theme, report: &ProgressReport, status: &str) {
    Clear.render(area, buf);
    let style = Style::default().bg(theme.bg_dark).fg(theme.text_primary);
    buf.set_style(area, style);
    let title_width = area.width.saturating_sub(33);
    if title_width > 0 {
        buf.set_stringn(
            area.x + 1,
            area.y,
            sanitize_toast_message(&report.title),
            (title_width - 1) as usize,
            style,
        );
    }
    let x = area.x + title_width + 1;
    let width = area.right() - x - 4;
    draw_meter(buf, Rect::new(x, area.y, width, 1), theme, report, status);
    buf.set_string(area.right() - 4, area.y, "[+]", style.fg(theme.accent_user));
}

/// Purpose: Present the task and its current step without a second transcript.
/// Input: The window rectangle, report and time estimate.
/// Output: A title bar, meter, activity and keyboard controls.
fn draw_window(buf: &mut Buffer, area: Rect, theme: &Theme, report: &ProgressReport, status: &str) {
    Clear.render(area, buf);
    let style = Style::default().bg(theme.bg_dark).fg(theme.text_primary);
    let accent = style.fg(theme.accent_user);
    Block::bordered()
        .style(style)
        .border_style(accent)
        .title(" Task progress ")
        .render(area, buf);
    buf.set_string(area.right() - 8, area.y, "[-] [x]", accent);
    let x = area.x + 2;
    let width = area.width - 4;
    let muted = style.fg(theme.text_secondary);
    let bold = style.add_modifier(Modifier::BOLD);
    buf.set_stringn(
        x,
        area.y + 1,
        sanitize_toast_message(&report.title),
        width as usize,
        bold,
    );
    draw_meter(
        buf,
        Rect::new(x, area.y + 2, width, 1),
        theme,
        report,
        status,
    );
    for (row, text) in [(3, &report.step), (4, &report.detail)] {
        if let Some(text) = text {
            buf.set_stringn(
                x,
                area.y + row,
                sanitize_toast_message(text),
                width as usize,
                style,
            );
        }
    }
    let hint = if width >= 38 {
        "Esc minimize   x hide   Arrows move"
    } else {
        "Esc minimize   x hide"
    };
    buf.set_stringn(x, area.y + 5, hint, width as usize, muted);
}

fn draw_meter(buf: &mut Buffer, area: Rect, theme: &Theme, report: &ProgressReport, status: &str) {
    let color = if report.stopped {
        theme.warning
    } else if report.finished() {
        theme.accent_success
    } else {
        theme.accent_running
    };
    // Keep the bar the same length as the ETA counts down.
    let (label, reserve) = if area.width >= 22 {
        (format!(" {:>3}%  {status}", report.percent), 18)
    } else {
        (format!(" {:>3}%", report.percent), 5)
    };
    let width = area.width.saturating_sub(reserve).max(1);
    render_progress_bar(
        buf,
        area.x,
        area.y,
        width,
        f32::from(report.percent) / 100.,
        color,
        theme.scrollbar_bg,
    );
    buf.set_stringn(
        area.x + width,
        area.y,
        label,
        (area.width - width) as usize,
        Style::default().fg(color).bg(theme.bg_dark),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    fn event(percent: u8, eta: u32) -> acp::SessionUpdate {
        let output = serde_json::json!({
            "type":"TaskProgress", "title":"Release", "percent":percent,
            "etaSeconds":eta, "step":"Step 2/3 · 50% · Test", "detail":"CI checks",
            "stopped":false
        });
        acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
            acp::ToolCallId::new("progress"),
            acp::ToolCallUpdateFields::new()
                .status(acp::ToolCallStatus::Completed)
                .raw_output(output),
        ))
    }

    fn draw(progress: &mut TaskProgress, bounds: Rect, now: Instant) -> String {
        let mut buf = Buffer::empty(bounds);
        progress.clear_hits();
        progress.draw(&mut buf, bounds, &Theme::current(), now);
        buf.content().iter().map(|cell| cell.symbol()).collect()
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            column,
            row,
            kind,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn clock_changes_eta_but_only_events_move_the_bar() {
        let mut progress = TaskProgress::default();
        let bounds = Rect::new(4, 3, 80, 24);
        progress.observe(&event(60, 12));
        let now = Instant::now();
        let chip = draw(&mut progress, bounds, now);
        assert!(chip.contains("60%  ETA 12s"), "{chip}");
        assert!(progress.needs_redraw(now + Duration::from_secs(1)));
        let late = draw(&mut progress, bounds, now + Duration::from_secs(13));
        assert!(late.contains("60%  ETA passed"));
        assert_eq!(chip.find("60%"), late.find("60%"));
        assert!(!progress.needs_tick());
        progress.observe(&event(85, 32));
        assert!(draw(&mut progress, bounds, Instant::now()).contains("85%  ETA 32s"));
        progress.stop();
        assert!(draw(&mut progress, bounds, Instant::now()).contains("85%  Stopped"));
        progress.observe(&event(100, 0));
        let now = Instant::now();
        assert!(draw(&mut progress, bounds, now).contains("100%  Done"));
        assert!(progress.needs_redraw(now + RESULT_LIFETIME));
        assert!(!draw(&mut progress, bounds, now + RESULT_LIFETIME).contains("Done"));
        assert!(!progress.needs_tick());
        assert!(progress.open());
        assert!(draw(&mut progress, bounds, now + RESULT_LIFETIME).contains("100%  Done"));
    }

    #[test]
    fn chip_window_drag_resize_and_dismissal() {
        let mut progress = TaskProgress::default();
        let bounds = Rect::new(5, 2, 100, 24);
        let down = MouseEventKind::Down(MouseButton::Left);
        let drag = MouseEventKind::Drag(MouseButton::Left);
        progress.observe(&event(60, 10));
        let now = Instant::now();
        draw(&mut progress, bounds, now);
        assert!(!progress.handle(&mouse(down, 5, 2)));
        assert!(progress.handle(&mouse(down, 101, 2)));
        let text = draw(&mut progress, bounds, now);
        assert!(
            text.contains("Step 2/3") && text.contains("CI checks"),
            "{text}"
        );
        let area = progress.area;
        assert!(progress.handle(&mouse(down, area.x + 5, area.y)));
        assert!(progress.handle(&mouse(drag, 0, 40)));
        progress.observe(&event(70, 20));
        draw(&mut progress, bounds, now);
        assert_eq!(progress.area.x, bounds.x);
        assert_eq!(progress.area.bottom(), bounds.bottom());
        assert!(progress.expanded());
        draw(&mut progress, Rect::new(4, 8, 31, 9), now);
        assert_eq!(progress.area.bottom(), 17);
        let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(progress.handle(&esc));
        draw(&mut progress, bounds, now);
        assert!(!progress.handle(&esc));
        assert!(progress.open());
        draw(&mut progress, bounds, now);
        let area = progress.area;
        assert!(progress.handle(&mouse(down, area.right() - 3, area.y)));
        progress.observe(&event(80, 1));
        assert!(draw(&mut progress, bounds, now).trim().is_empty());
        assert!(!progress.handle(&esc));
        assert!(progress.open());
        for width in 0..60 {
            for height in [0, 1, 6, 7, 14] {
                draw(&mut progress, Rect::new(2, 1, width, height), now);
            }
        }
    }
}
