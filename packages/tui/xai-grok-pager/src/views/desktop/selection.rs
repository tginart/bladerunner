//! Keep a selection tied to the terminal text visible when the gesture begins.

use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    style::Modifier,
};
use unicode_width::UnicodeWidthChar;
use uuid::Uuid;

pub(super) struct Selection {
    pub window: Uuid,
    pub anchor: Position,
    pub head: Position,
    pub dragging: bool,
    pub moving: bool,
    pub snapshot: String,
}

impl Selection {
    pub fn contains(&self, pos: Position) -> bool {
        let a = (self.anchor.y, self.anchor.x);
        let b = (self.head.y, self.head.x);
        (a.min(b)..=a.max(b)).contains(&(pos.y, pos.x))
    }

    pub fn text(&self) -> String {
        let mut rows = Vec::new();
        for (y, line) in self.snapshot.lines().enumerate() {
            if y < self.anchor.y.min(self.head.y) as usize {
                continue;
            }
            if y > self.anchor.y.max(self.head.y) as usize {
                break;
            }
            let mut x = 0;
            let mut selected = String::new();
            let mut include = false;
            for c in line.chars() {
                let width = c.width().unwrap_or(0);
                if width > 0 {
                    include = self.contains(Position::new(x, y as u16));
                }
                if include {
                    selected.push(c);
                }
                x += width as u16;
            }
            rows.push(selected);
        }
        rows.join("\n")
    }

    pub fn paint(&self, buf: &mut Buffer, body: Rect) {
        for y in 0..body.height {
            for x in 0..body.width {
                if self.contains(Position::new(x, y)) {
                    buf[(body.x + x, body.y + y)]
                        .modifier
                        .insert(Modifier::REVERSED);
                }
            }
        }
    }
}
