//! Purpose: Move a window between the desktop and its dock item on a terminal cell grid.
//! Input: A snapshot of the window, the dock item, and elapsed time.
//! Output: A temporary image and click targets for the window on its way back.

use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use unicode_width::UnicodeWidthStr;
use uuid::Uuid;

use super::Hit;
use super::render::DockLayout;

const TRAVEL: Duration = Duration::from_millis(360);
const HIGHLIGHT: Duration = Duration::from_millis(180);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Minimize,
    Restore,
}

/// Purpose: Keep the dock and window in the same positions throughout the transition.
/// Input: The original dock page and the full-size window image.
/// Output: A temporary frame that can reverse before it reaches the dock.
pub(super) struct DockAnimation {
    pub window: Uuid,
    pub snapshot: Buffer,
    pub dock: DockLayout,
    pub slot: Rect,
    pub direction: Direction,
    pub started: Instant,
}

impl DockAnimation {
    /// Reverse a minimize in place if the user clicks the destination early.
    pub fn reverse(&mut self, now: Instant) {
        let elapsed = now.duration_since(self.started);
        self.started = now - TRAVEL.saturating_sub(elapsed);
        self.direction = Direction::Restore;
    }

    pub fn finished(&self, now: Instant) -> bool {
        let duration = match self.direction {
            Direction::Minimize => TRAVEL + HIGHLIGHT,
            Direction::Restore => TRAVEL,
        };
        now.duration_since(self.started) >= duration
    }

    pub fn draw(&self, buf: &mut Buffer, hits: &mut Vec<(Rect, Hit)>) {
        let fraction = self.started.elapsed().div_duration_f32(TRAVEL);
        let progress = match self.direction {
            Direction::Minimize if fraction >= 1.0 => return,
            Direction::Minimize => fraction,
            Direction::Restore => (1.0 - fraction).max(0.0),
        };
        for (row, src_y) in frame_rows(self.snapshot.area, self.slot, progress) {
            draw_row(buf, row, &self.snapshot, src_y);
            if self.direction == Direction::Restore {
                // A click completes the restore without reaching a window behind it.
                hits.push((row, Hit::Restore(self.window)));
            }
        }
    }
}

/// Purpose: Let the lower edge reach the dock before the title bar.
/// Input: The window bounds, the dock item, and progress from 0 to 1.
/// Output: The destination rectangle and the source line for each row.
fn frame_rows(source: Rect, target: Rect, progress: f32) -> impl Iterator<Item = (Rect, u16)> {
    let head = smooth((progress - 0.12) / 0.88);
    let tail = smooth(progress / 0.60);
    let top = blend(source.y, target.y, head);
    let bottom = blend(source.bottom() - 1, target.y, tail);
    (top..=bottom).map(move |y| {
        let depth = f32::from(y - top) / f32::from((bottom - top).max(1));
        let pull = head + (tail - head) * smooth(depth);
        let left = blend(source.x, target.x, pull);
        let right = blend(source.right(), target.right(), pull);
        let src_y = blend(source.y, source.bottom() - 1, depth);
        (Rect::new(left, y, right - left, 1), src_y)
    })
}

/// Purpose: Keep text readable at full scale and use thin strokes as it shrinks.
/// Input: A destination row and a row of the window image.
/// Output: Scaled cells that retain their colors and fit within the row.
fn draw_row(buf: &mut Buffer, row: Rect, snapshot: &Buffer, src_y: u16) {
    let source = snapshot.area;
    // Crop the title and near-full-size rows so individual letters never drop out.
    let compressed = src_y != source.y && row.width < source.width - source.width / 4;
    for x in row.x..row.right() {
        let src_x = if compressed || row.width > source.width {
            let fraction = f32::from(x - row.x) / f32::from((row.width - 1).max(1));
            blend(source.x, source.right() - 1, fraction)
        } else if x == row.right() - 1 {
            source.right() - 1
        } else {
            source.x + (x - row.x)
        };
        let cell = &mut buf[(x, row.y)];
        cell.clone_from(&snapshot[(src_x, src_y)]);
        if compressed && !matches!(cell.symbol(), " " | "│") {
            cell.set_char('─');
            cell.modifier = Modifier::DIM;
        } else if cell.symbol().width() > 1
            && (row.width > source.width || x >= row.right().saturating_sub(2))
        {
            cell.set_char(' ');
        }
    }
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn blend(from: u16, to: u16, t: f32) -> u16 {
    (f32::from(from) + (f32::from(to) - f32::from(from)) * t).round() as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Purpose: Check the path between a window and its dock item.
    /// Input: Three frames with known progress and a nonzero desktop origin.
    /// Output: The bottom arrives first. The last frame fits the dock item exactly.
    #[test]
    fn window_tapers_into_the_dock() {
        let area = Rect::new(3, 1, 80, 25);
        let source = Rect::new(5, 3, 40, 16);
        let target = Rect::new(61, 25, 10, 1);
        let mut image = Buffer::empty(source);
        for cell in &mut image.content {
            cell.set_char('x');
        }
        let frame = |progress| {
            let mut buf = Buffer::empty(area);
            for (row, src_y) in frame_rows(source, target, progress) {
                draw_row(&mut buf, row, &image, src_y);
            }
            area.positions()
                .filter(|&p| buf[p].symbol() != " ")
                .collect::<Vec<_>>()
        };
        assert_eq!(frame(0.0), source.positions().collect::<Vec<_>>());
        let middle = frame(0.6);
        let top = middle.first().unwrap();
        assert!(top.y > source.y && top.y < target.y);
        assert!(top.x > source.x && top.x < target.x);
        assert!(middle.iter().filter(|p| p.y == top.y).count() > usize::from(target.width));
        assert!(middle.ends_with(&target.positions().collect::<Vec<_>>()));
        assert_eq!(frame(1.0), target.positions().collect::<Vec<_>>());
    }
}
