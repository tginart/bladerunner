//! Menu component — renders shortcut key menus.

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use unicode_width::UnicodeWidthStr;

use crate::app::assistant_home::Briefing;
use crate::theme::Theme;

use super::logo::logo_visual_width;

pub(super) fn briefing_height(chief: Option<&Briefing>) -> u16 {
    chief.map_or(0, |c| if c.lines.is_empty() { 2 } else { 5 })
}

/// Purpose: Put a local briefing above the actions in either Home layout.
/// Input: The menu column and the current Chief. Output: Only actionable hit areas.
/// Note: On a short terminal the briefing yields space to the actions.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_home_menu(
    area: Rect,
    buf: &mut Buffer,
    theme: &Theme,
    items: &[(&str, &str)],
    chief: Option<&Briefing>,
    selected: Option<usize>,
    mouse_pos: Option<(u16, u16)>,
    min_width: u16,
) -> Vec<Rect> {
    let Some(chief) = chief else {
        return render_menu(area, buf, theme, items, selected, mouse_pos, min_width);
    };
    let height = briefing_height(Some(chief))
        .min(area.height.saturating_sub(items.len() as u16).max(1))
        .min(area.height);
    let actions = Rect {
        y: area.y + height,
        height: area.height - height,
        ..area
    };
    let rects = render_menu(
        actions,
        buf,
        theme,
        items,
        selected,
        mouse_pos,
        min_width.max(52).min(area.width),
    );
    if height > 0 {
        let column = rects.first().copied().unwrap_or(area);
        draw_briefing(
            Rect {
                y: area.y,
                height,
                ..column
            },
            buf,
            theme,
            chief,
        );
    }
    rects
}

/// Purpose: Wrap short updates, leave room for status and mark clipped text.
/// Input: The available cells and cached text. Output: A heading and up to three lines.
fn draw_briefing(area: Rect, buf: &mut Buffer, theme: &Theme, chief: &Briefing) {
    let width = area.width as usize;
    if width == 0 {
        return;
    }
    let heading = format!("◆ {} · Chief of Staff", chief.name);
    let status = format!("● {}", chief.status);
    let status_color = match chief.status.as_str() {
        "Online" => theme.accent_success,
        "Working" | "Connecting" => theme.accent_user,
        _ => theme.accent_error,
    };
    let status_width = status.width().min(width.saturating_sub(12));
    let title_width = width.saturating_sub(status_width + 1);
    let title_style = Style::default()
        .fg(theme.accent_user)
        .add_modifier(Modifier::BOLD);
    buf.set_stringn(area.x, area.y, heading, title_width, title_style);
    buf.set_stringn(
        area.right() - status_width as u16,
        area.y,
        status,
        status_width,
        Style::default().fg(status_color),
    );
    if area.height < 2 {
        return;
    }
    let count = usize::from(area.height - 2);
    let mut lines = chief
        .lines
        .iter()
        .flat_map(|line| textwrap::wrap(line, width))
        .peekable();
    for row in 0..count {
        let Some(line) = lines.next() else { break };
        let y = area.y + 1 + row as u16;
        let clipped = row + 1 == count && lines.peek().is_some();
        let style = Style::default().fg(theme.text_primary);
        buf.set_stringn(area.x, y, &line, width - usize::from(clipped), style);
        if clipped {
            buf.set_string(area.right() - 1, y, "…", style);
        }
    }
    buf.set_string(
        area.x,
        area.bottom() - 1,
        "─".repeat(width),
        Style::default().fg(theme.gray),
    );
}

/// Render the welcome menu rows as `label … shortcut`, padded within each row.
/// Returns the Rect for each item row (for hit-testing clicks and hover).
pub fn render_menu(
    area: Rect,
    buf: &mut Buffer,
    theme: &Theme,
    items: &[(&str, &str)],
    selected: Option<usize>,
    mouse_pos: Option<(u16, u16)>,
    min_width_hint: u16,
) -> Vec<Rect> {
    let label_style = Style::default()
        .fg(theme.text_primary)
        .add_modifier(Modifier::BOLD);
    let label_selected_style = Style::default()
        .fg(theme.text_primary)
        .bg(theme.bg_highlight)
        .add_modifier(Modifier::BOLD);
    let key_style = Style::default().fg(theme.gray_bright);
    let key_selected_style = Style::default()
        .fg(theme.gray_bright)
        .bg(theme.bg_highlight);

    // Width: label + gap + key. Keep a 4-col gap between label and key for
    // readability.
    let content_min: u16 = items
        .iter()
        .map(|(key, label)| (key.len() + label.len() + 4) as u16)
        .max()
        .unwrap_or(0);
    let menu_width = logo_visual_width(area.height)
        .max(30)
        .max(content_min)
        .max(min_width_hint);

    let [_, menu_centered, _] = Layout::horizontal([
        Constraint::Min(0),
        Constraint::Length(menu_width),
        Constraint::Min(0),
    ])
    .flex(Flex::Center)
    .areas(area);

    let mut rects = Vec::with_capacity(items.len());
    let mut y = menu_centered.y;
    for (i, (key, label)) in items.iter().enumerate() {
        if y >= menu_centered.y + menu_centered.height {
            break;
        }

        let is_selected = selected == Some(i);
        let key_width = key.len() as u16;
        let label_len = (label.len() as u16).min(menu_centered.width.saturating_sub(key_width + 1));

        let row_rect = Rect {
            x: menu_centered.x,
            y,
            width: menu_centered.width,
            height: 1,
        };
        rects.push(row_rect);

        // Fill row background when selected/hovered
        if is_selected {
            let hover_bg = Style::default().bg(theme.bg_highlight);
            for x in menu_centered.x..menu_centered.x + menu_centered.width {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_style(hover_bg);
                }
            }
        }

        // Label, flush with the left edge of the menu column.
        let lstyle = if is_selected {
            label_selected_style
        } else {
            label_style
        };
        buf.set_span(menu_centered.x, y, &Span::styled(*label, lstyle), label_len);

        // Key shortcut flush with the right edge of the menu column.
        let kstyle = if is_selected {
            key_selected_style
        } else {
            key_style
        };
        buf.set_span(
            menu_centered.x + menu_centered.width.saturating_sub(key_width),
            y,
            &Span::styled(*key, kstyle),
            key_width,
        );

        // [x] dismiss affordance restyling (for the import row)
        if let Some(x_offset) = key.rfind("[x]") {
            let key_x_start = menu_centered.x + menu_centered.width - key_width;
            let dismiss_start = key_x_start + x_offset as u16;
            let dismiss_end = dismiss_start + 3;
            let mouse_on_dismiss = mouse_pos
                .is_some_and(|(mx, my)| my == y && mx >= dismiss_start && mx < dismiss_end);
            let dismiss_color = if mouse_on_dismiss {
                theme.text_primary
            } else {
                theme.gray_bright
            };
            let dismiss_style = if is_selected {
                Style::default()
                    .fg(dismiss_color)
                    .bg(theme.bg_highlight)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(dismiss_color)
                    .add_modifier(Modifier::BOLD)
            };
            for (offset, ch) in "[x]".chars().enumerate() {
                let col = dismiss_start + offset as u16;
                if let Some(cell) = buf.cell_mut((col, y)) {
                    cell.set_char(ch);
                    cell.set_style(dismiss_style);
                }
            }
        }

        y += 1;
    }

    rects
}
