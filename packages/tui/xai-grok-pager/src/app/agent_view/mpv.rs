//! Purpose: Keep a local mpv session inside a terminal playback area.
//! Input: The video path, the Kitty image ID and user actions.
//! Output: The video controls and the placement for each frame.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use parking_lot::Mutex;
use ratatui::{buffer::Buffer, layout::Rect, style::Style};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{AgentPane, AgentView};
use crate::app::app_view::InputOutcome;
use crate::render::SafeBuf;
use crate::scrollback::render::InlineMediaPlacement;
use crate::theme::Theme;

#[cfg(unix)]
mod unix;

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
// Posters use ascending IDs from 2. Reserve a separate placement for the popup.
const POPUP_ID: u32 = u32::MAX;

/// Purpose: Bind the video to its owner. Drop the task when the video leaves the view.
/// Input: A local file and a terminal writer. Output: A single active session.
pub(crate) struct Player {
    pub(super) path: PathBuf,
    id: u32,
    output: Arc<Mutex<Output>>,
    commands: mpsc::UnboundedSender<Value>,
    task: tokio::task::JoinHandle<()>,
    controls: Controls,
    last_status: Status,
    drag: Option<Rect>,
    pub(super) visible: bool,
}

#[derive(Default)]
struct Output {
    placement: String,
    closed: bool,
    has_frame: bool,
    status: Status,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Status {
    position_s: f64,
    duration_s: f64,
    paused: bool,
    muted: bool,
}

#[derive(Default)]
struct Controls {
    frame: Rect,
    pause: Rect,
    open: Rect,
    timeline: Rect,
    mute: Rect,
    stop: Rect,
}

impl Player {
    pub(super) fn start_popup(path: &Path) -> Option<Self> {
        Self::start(path, POPUP_ID)
    }

    pub(super) fn is_popup(&self) -> bool {
        self.id == POPUP_ID
    }

    /// Purpose: Give mpv a private connection and access to one image only.
    /// Input: A visible poster path and its image ID.
    /// Output: A player, or None when the terminal has no local Kitty backend.
    #[cfg(unix)]
    pub(super) fn start(path: &Path, id: u32) -> Option<Self> {
        if !crate::inline_media_ffmpeg::can_play_with_mpv() || !path.is_file() {
            return None;
        }
        let writer = crate::render::draw::current_escape_writer()?;
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        let path = path.to_owned();
        let file = path.clone();
        let (commands, rx) = mpsc::unbounded_channel();
        let output = Arc::new(Mutex::new(Output::default()));
        let target = output.clone();
        let task = runtime.spawn(async move {
            if let Err(error) = unix::play(&file, id, &target, writer, rx).await {
                tracing::warn!(%error, "inline mpv playback failed");
            }
        });
        Some(Self {
            path,
            id,
            output,
            commands,
            task,
            controls: Controls::default(),
            last_status: Status::default(),
            drag: None,
            visible: false,
        })
    }

    #[cfg(not(unix))]
    pub(super) fn start(_: &Path, _: u32) -> Option<Self> {
        None
    }

    /// Purpose: Keep the frame target in step with scroll and resize events.
    /// Input: The new visible rectangle. Output: The same command for a paused frame.
    pub(super) fn place(&mut self, placement: &InlineMediaPlacement) -> Option<String> {
        let area = placement.screen_rect;
        let (cols, rows) = frame_size(
            area.width,
            placement.full_rows,
            crossterm::terminal::window_size().ok(),
        );
        let top = placement.top_crop_rows;
        let visible = area.height.min(rows.saturating_sub(top));
        if visible == 0 || cols == 0 {
            return None;
        }
        let pixel_y = |row| u32::from(row) * HEIGHT / u32::from(rows);
        let crop = crate::terminal::image::place_kitty_image_cropped(
            self.id,
            cols,
            visible,
            -1,
            0,
            pixel_y(top),
            WIDTH,
            pixel_y(top + visible) - pixel_y(top),
        );
        let x = area.x + (area.width - cols) / 2;
        Some(self.set_placement(format!("\x1b[{};{}H{crop}", area.y + 1, x + 1)))
    }

    fn set_placement(&mut self, escape: String) -> String {
        self.visible = true;
        self.controls = Controls::default();
        let mut output = self.output.lock();
        output.placement.clone_from(&escape);
        self.last_status = output.status;
        escape
    }

    fn send(&self, command: Value) {
        // A closed channel means the next tick will restore the poster.
        if self.commands.send(command).is_err() {
            tracing::debug!("mpv session already ended");
        }
    }

    pub(super) fn toggle_pause(&self) {
        self.send(json!(["cycle", "pause"]));
    }

    fn scrub(&self, bar: Rect, col: u16) {
        let percent = seek_percent(bar, col);
        self.send(json!(["seek", percent, "absolute-percent+exact"]));
    }

    /// Purpose: Fit the timeline and controls into the reserved button row.
    /// Input: The row under the video. Output: The Play and Open button areas.
    pub(super) fn draw_controls(
        &mut self,
        buf: &mut Buffer,
        row: Rect,
        theme: &Theme,
    ) -> (Rect, Rect) {
        let status = self.last_status;
        let mut x = row.x;
        let mut label = |text: &str, x: u16| {
            let rect = Rect::new(x, row.y, text.len() as u16, 1);
            if rect.right() > row.right() {
                return Rect::default();
            }
            buf.set_string_safe(x, row.y, text, Style::default().fg(theme.text_primary));
            rect
        };
        let pause = label(if status.paused { "[Play] " } else { "[Pause]" }, x);
        x += 8;
        if row.width >= 49 {
            let time = format!(
                "{} / {}",
                clock(status.position_s),
                clock(status.duration_s)
            );
            label(&time, x);
            x += time.len() as u16 + 1;
        }
        let mut right = row.right();
        let mut right_button = |text: &str| {
            let left = right.saturating_sub(text.len() as u16);
            if left < x + 6 {
                return Rect::default();
            }
            right = left - 1;
            label(text, left)
        };
        let open = if crate::link_opener::prefers_native_video() {
            right_button("[Open]")
        } else {
            Rect::default()
        };
        self.controls.stop = right_button("[Stop]");
        self.controls.mute = right_button(if status.muted { "[Unmute]" } else { "[Mute]  " });
        let width = right.saturating_sub(x);
        if width >= 2 && status.duration_s > 0.0 {
            self.controls.timeline = Rect::new(x, row.y, width, 1);
            let progress = (status.position_s / status.duration_s).clamp(0.0, 1.0);
            let head = (progress * f64::from(width - 1)).round() as u16;
            for i in 0..width {
                let color = if i <= head {
                    theme.accent_user
                } else {
                    theme.gray_dim
                };
                buf[(x + i, row.y)]
                    .set_char(if i == head { '●' } else { '─' })
                    .set_fg(color);
            }
        }
        (pause, open)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Serialize the final frame with removal so it cannot revive the image.
        self.output.lock().closed = true;
        self.task.abort();
    }
}

impl AgentView {
    /// Purpose: Keep video and controls above the desktop, editor and conversation.
    /// Input: The agent viewport and frame buffer. Output: A scoped Kitty placement.
    pub(super) fn draw_video_popup(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
    ) -> Option<crate::terminal::overlay::PostFlush> {
        use crate::terminal::{image::place_kitty_image, overlay::PostFlush};
        use ratatui::widgets::{Clear, Widget};

        Clear.render(area, buf);
        let theme = Theme::current();
        let style = Style::default().fg(theme.text_primary);
        if area.width < 20 || area.height < 6 {
            self.stop_mpv();
            self.video_request = None;
            return None;
        }
        let Some(player) = &mut self.mpv else {
            buf.set_string_safe(area.x + 1, area.y + 1, "Loading preview…", style);
            return None;
        };
        let (cols, rows) = frame_size(
            area.width - 4,
            (area.height - 5).min(36),
            crossterm::terminal::window_size().ok(),
        );
        let x = area.x + (area.width - cols) / 2;
        let y = area.y + (area.height - rows) / 2;
        let frame = Rect::new(x, y, cols, rows);
        let place = place_kitty_image(player.id, cols, rows, -1);
        let escape = player.set_placement(format!("\x1b[{};{}H{place}", y + 1, x + 1));
        let title = player.path.file_name()?.to_string_lossy();
        buf.set_stringn(x, y - 2, title, cols as usize, style);
        let row = Rect::new(x, y + rows + 1, cols, 1);
        let (pause, open) = player.draw_controls(buf, row, &theme);
        player.controls.pause = pause;
        player.controls.open = open;
        player.controls.frame = frame;
        buf.set_stringn(
            x,
            area.bottom() - 1,
            "Space  Play / pause     ← →  Seek 5s     M  Mute     Esc  Close",
            cols as usize,
            Style::default().fg(theme.gray),
        );
        Some(PostFlush::plain(escape))
    }

    /// Purpose: Keep the underlying prompt or desktop from consuming video input.
    /// Input: One terminal event. Output: Its effect on the player.
    pub(super) fn video_popup_input(&mut self, event: &Event) -> InputOutcome {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    return InputOutcome::Unchanged;
                }
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                    self.video_request = None;
                    self.stop_mpv();
                } else {
                    self.mpv_key(key);
                }
            }
            Event::Mouse(mouse) if !matches!(mouse.kind, MouseEventKind::Moved) => {
                self.mpv_mouse(mouse);
            }
            _ => return InputOutcome::Unchanged,
        }
        InputOutcome::Changed
    }

    /// Purpose: Restore the poster after exit or try FFmpeg if mpv cannot start.
    /// Input: The current session. Output: Whether the controls need a redraw.
    pub(crate) fn tick_mpv(&mut self) -> bool {
        let Some(player) = &self.mpv else {
            return false;
        };
        if !player.task.is_finished() {
            return player.output.lock().status != player.last_status;
        }
        let failed = !player.output.lock().has_frame;
        let path = player.path.clone();
        let popup = player.is_popup();
        self.stop_mpv();
        if failed && popup {
            self.load_video_preview(&path);
        } else if failed {
            if crate::inline_media_ffmpeg::ffmpeg_available() {
                self.load_video_frames(&path);
                self.show_toast("mpv could not play this file. Trying silent preview.");
            } else {
                self.show_toast("Playback failed. Check that mpv supports Kitty output.");
            }
        }
        true
    }

    pub(crate) fn stop_mpv(&mut self) {
        if let Some(player) = self.mpv.take() {
            // The current image ID now holds video pixels, not the cached poster.
            if !player.is_popup() {
                self.inline_media_ids.remove(&player.path);
            }
            let clear = crate::terminal::image::clear_kitty_image(player.id);
            drop(player);
            crate::render::draw::with_queued_stderr(|out| out.extend(clear.as_bytes()));
        }
    }

    /// Purpose: Control the player only when the scrollback pane has focus.
    /// Input: A key press. Output: None for ordinary navigation and shortcuts.
    pub(super) fn mpv_key(&mut self, key: &KeyEvent) -> Option<InputOutcome> {
        let player = self.mpv.as_ref()?;
        if key.modifiers != KeyModifiers::NONE {
            return None;
        }
        match key.code {
            KeyCode::Char(' ') => player.toggle_pause(),
            KeyCode::Char('m') => player.send(json!(["cycle", "mute"])),
            KeyCode::Left => player.send(json!(["seek", -5, "relative+exact"])),
            KeyCode::Right => player.send(json!(["seek", 5, "relative+exact"])),
            KeyCode::Char('q') if player.is_popup() => self.stop_mpv(),
            KeyCode::Esc => self.stop_mpv(),
            _ => return None,
        }
        Some(InputOutcome::Changed)
    }

    /// Purpose: Capture a scrub gesture before the text selection handler.
    /// Input: A mouse event. Output: True if a control consumed the event.
    pub(in crate::app) fn mpv_mouse(&mut self, mouse: &MouseEvent) -> bool {
        let Some(player) = self.mpv.as_mut() else {
            return false;
        };
        let popup = player.is_popup();
        let pos = (mouse.column, mouse.row).into();
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                player.drag = None;
                if player.controls.timeline.contains(pos) {
                    player.drag = Some(player.controls.timeline);
                    player.scrub(player.controls.timeline, mouse.column);
                } else if player.controls.frame.contains(pos) || player.controls.pause.contains(pos)
                {
                    player.toggle_pause();
                } else if player.controls.open.contains(pos) {
                    let path = player.path.clone();
                    self.open_video(&path);
                } else if player.controls.mute.contains(pos) {
                    player.send(json!(["cycle", "mute"]));
                } else if player.controls.stop.contains(pos) {
                    self.stop_mpv();
                } else {
                    return false;
                }
                if !popup {
                    self.set_active_pane(AgentPane::Scrollback, false);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if player.drag.is_some() => {
                player.scrub(player.drag.unwrap(), mouse.column);
            }
            MouseEventKind::Up(MouseButton::Left) if player.drag.is_some() => {
                let bar = player.drag.take().unwrap();
                player.scrub(bar, mouse.column);
            }
            _ => return false,
        }
        true
    }
}

/// Purpose: Preserve the video aspect ratio across fonts and display scales.
/// Input: The available grid and the terminal's pixel and cell dimensions.
/// Output: The full video size in cells, before any scroll crop.
fn frame_size(
    max_cols: u16,
    max_rows: u16,
    size: Option<crossterm::terminal::WindowSize>,
) -> (u16, u16) {
    let Some(size) = size.filter(|s| s.columns > 0 && s.rows > 0 && s.width > 0 && s.height > 0)
    else {
        return crate::terminal::image::fit_image_to_cells(WIDTH, HEIGHT, max_cols, max_rows);
    };
    let cell_w = f64::from(size.width) / f64::from(size.columns);
    let cell_h = f64::from(size.height) / f64::from(size.rows);
    let cols_per_row = f64::from(WIDTH) * cell_h / (f64::from(HEIGHT) * cell_w);
    let rows = (f64::from(max_cols) / cols_per_row).round() as u16;
    let cols = (f64::from(max_rows) * cols_per_row).round() as u16;
    (cols.max(1).min(max_cols), rows.max(1).min(max_rows))
}

fn seek_percent(bar: Rect, column: u16) -> f64 {
    let offset = column.saturating_sub(bar.x).min(bar.width - 1);
    100.0 * f64::from(offset) / f64::from(bar.width - 1)
}

fn clock(seconds: f64) -> String {
    let seconds = seconds as u32;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests;
