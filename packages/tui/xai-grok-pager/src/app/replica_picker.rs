//! Purpose: Allocate a draft's N-shot replicas among usable session models.
//! Input: The draft count, the session catalog, and clicks in the prompt header.
//! Output: One optional model override per replica. Empty slots inherit the parent.

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;

use crate::acp::ModelState;
use crate::acp::model_state::platform_lock;
use crate::slash::commands::model::provider_label;
use crate::theme::Theme;

#[derive(Debug)]
enum Control {
    Toggle,
    Page(usize),
    Add(String),
    Remove(String),
}

#[derive(Debug, Default)]
pub(crate) struct ReplicaPicker {
    slots: Vec<Option<String>>,
    expanded: bool,
    page: usize,
    hits: Vec<(Rect, Control)>,
}

impl ReplicaPicker {
    pub(crate) fn resize(&mut self, count: usize) {
        self.slots.resize(count, None);
        if count == 0 {
            *self = Self::default();
        }
    }

    pub(crate) fn clear_hits(&mut self) {
        self.hits.clear();
    }

    pub(crate) fn overrides(&self, count: usize) -> Vec<Option<String>> {
        let mut slots = self.slots.clone();
        slots.resize(count, None);
        slots
    }

    /// Build the menu only while it is expanded. The inherited model always comes first.
    pub(crate) fn model_rows(&self, models: &ModelState) -> Vec<(Option<String>, String)> {
        if !self.expanded {
            return Vec::new();
        }
        let mut rows = vec![(
            None,
            models
                .current_model_name()
                .unwrap_or_else(|| "Current model".into()),
        )];
        for (id, info) in &models.available {
            if models.current.as_ref() == Some(id) || platform_lock(info).is_some() {
                continue;
            }
            let label = match provider_label(id, info) {
                Some(provider) => format!("{} · {provider}", info.name),
                None => info.name.clone(),
            };
            rows.push((Some(id.0.to_string()), label));
        }
        rows
    }

    /// Purpose: Draw the chip and one page of model counts above the editor.
    /// Input: The prompt rectangle, reserved rows, and session catalog.
    /// Output: Visible controls and their click targets for this frame.
    pub(crate) fn draw(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        rows: u16,
        choices: &[(Option<String>, String)],
    ) {
        if area.width < 5 || area.height == 0 {
            return;
        }
        let theme = Theme::current();
        let style = Style::default()
            .bg(theme.bg_highlight)
            .fg(theme.text_primary);
        let x = area.x + 2;
        let width = area.width - 4;
        let count = self.slots.len();
        let noun = if count == 1 { "replica" } else { "replicas" };
        let arrow = if self.expanded { "▾" } else { "▸" };
        let label = format!(" {arrow} {count} {noun} ");
        let (end, _) = buf.set_stringn(x, area.y, label, width as usize, style);
        self.hits
            .push((Rect::new(x, area.y, end - x, 1), Control::Toggle));
        let rows = rows.min(area.height.saturating_sub(1)) as usize;
        if rows == 0 {
            return;
        }

        let pages = choices.len().div_ceil(rows);
        self.page = self.page.min(pages.saturating_sub(1));
        if pages > 1 {
            for (index, (symbol, page)) in [
                (" < ", self.page.saturating_sub(1)),
                (" > ", (self.page + 1).min(pages - 1)),
            ]
            .into_iter()
            .enumerate()
            {
                let left = end + 3 * index as u16;
                if left + 3 <= area.right() {
                    buf.set_string(left, area.y, symbol, style);
                    self.hits
                        .push((Rect::new(left, area.y, 3, 1), Control::Page(page)));
                }
            }
        }
        for (row, (model, name)) in choices.iter().skip(self.page * rows).take(rows).enumerate() {
            let y = area.y + 1 + row as u16;
            let assigned = self.slots.iter().filter(|s| *s == model).count();
            let controls = if model.is_some() {
                format!("− {assigned:>2} +  ")
            } else {
                format!("  {assigned:>2}    ")
            };
            buf.set_stringn(x, y, format!("{controls}{name}"), width as usize, style);
            if let Some(model) = model
                && width >= 6
            {
                self.hits
                    .push((Rect::new(x, y, 2, 1), Control::Remove(model.clone())));
                self.hits
                    .push((Rect::new(x + 4, y, 2, 1), Control::Add(model.clone())));
            }
        }
    }

    /// Transfer one slot between the inherited model and the selected model.
    pub(crate) fn click(&mut self, x: u16, y: u16) -> bool {
        let Some((_, control)) = self
            .hits
            .iter()
            .find(|(area, _)| area.contains(Position { x, y }))
        else {
            return false;
        };
        match control {
            Control::Toggle => self.expanded = !self.expanded,
            Control::Page(page) => self.page = *page,
            Control::Add(model) => {
                if let Some(slot) = self.slots.iter_mut().find(|s| s.is_none()) {
                    *slot = Some(model.clone());
                }
            }
            Control::Remove(model) => {
                if let Some(slot) = self
                    .slots
                    .iter_mut()
                    .rev()
                    .find(|s| s.as_ref() == Some(model))
                {
                    *slot = None;
                }
            }
        }
        true
    }
}
