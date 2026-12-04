/*
Purpose: Draw the file tree and read-only preview inside the conversation area.
Input: The browser state, frame buffer, and available rectangle.
Output: The frame cells and mouse hit rectangles for the current frame.
*/

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, StatefulWidget, Widget};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;
use crate::views::file_search::line_viewer::LineViewerState;
use crate::views::list_pane::ListPane;

use super::{FileBrowserState, Focus, HitAreas, LayoutPicker, ReviewAction, review::Scope};

pub(super) const SPLIT_MIN_WIDTH: u16 = 64;

/*
Purpose: Draw a split browser or one focused pane on a narrow terminal.
Input: The view state, buffer, and available rectangle.
Output: The frame cells and current mouse hit areas.
*/
pub(super) fn render(browser: &mut FileBrowserState, buf: &mut Buffer, area: Rect) {
    if area != browser.hits.area {
        browser.clear_pointer();
    }
    browser.hits = HitAreas {
        area,
        ..HitAreas::default()
    };
    if area.width < 8 || area.height < 5 {
        return;
    }
    let theme = Theme::current();
    Clear.render(area, buf);
    buf.set_style(
        area,
        Style::default().fg(theme.text_primary).bg(theme.bg_base),
    );
    let shows_tree = browser.shows_tree(area.width);
    let label = if browser.copilot() {
        "[Copilot ●]"
    } else {
        "[Copilot]"
    };
    let right = right_control(browser, buf, area, area.right(), label, 'C', &theme);
    let tree_label = if shows_tree {
        "[Hide tree]"
    } else {
        "[Show tree]"
    };
    let right = right_control(browser, buf, area, right, tree_label, 'T', &theme);
    buf.set_stringn(
        area.x,
        area.y,
        format!("Files — {}", browser.root.display()),
        usize::from(right.saturating_sub(area.x)),
        Style::default().fg(theme.path),
    );
    let mut body = Rect::new(area.x, area.y + 1, area.width, area.height - 3);
    if browser.copilot()
        && body.height > 1
        && browser.editor.is_none()
        && browser.editor_choice.is_none()
    {
        let used = render_review_bar(browser, buf, body, &theme);
        body.y += used;
        body.height -= used;
    }
    let is_split = shows_tree && area.width >= SPLIT_MIN_WIDTH;
    let tree_width = if is_split {
        (area.width / 3).clamp(22, 36)
    } else {
        area.width
    };
    if shows_tree {
        render_tree(
            browser,
            buf,
            Rect::new(body.x, body.y, tree_width, body.height),
            &theme,
        );
    }
    if is_split || !shows_tree {
        let preview = if is_split {
            Rect::new(
                body.x + tree_width,
                body.y,
                body.width - tree_width,
                body.height,
            )
        } else {
            body
        };
        render_preview(browser, buf, preview, &theme);
    }
    let default_hint = if browser.editor.is_some() {
        "Ctrl+]: focus tree · Tab: focus editor · Exit editor normally to return to preview"
    } else if browser.tree_collapsed {
        "T: show tree · Tab: focus prompt · L: layout"
    } else {
        "Tab: tree → preview → prompt · Enter: open · ←/→: collapse/expand · L: layout"
    };
    let review_status = if browser.review.resolving {
        Some("Applying review decision…".into())
    } else if browser.copilot() && browser.editor.is_none() {
        browser.review.message.clone().or_else(|| {
            Some(
                match browser
                    .review
                    .selected
                    .and_then(|i| browser.review.hunks.get(i))
                {
                    Some(h) => format!(
                        "{} · line {} · {} pending",
                        h.path.display(),
                        h.line_info.new_start.max(1),
                        browser.review.hunks.len()
                    ),
                    None => format!("{} pending agent changes", browser.review.hunks.len()),
                },
            )
        })
    } else {
        None
    };
    let hovered_action = browser.pointer.and_then(|point| {
        let action = browser
            .hits
            .hunk_controls
            .iter()
            .find(|(rect, _, _)| rect.contains(point.into()))
            .map(|(_, _, action)| *action)
            .or_else(|| browser.hits.hover_action.map(|(_, target)| target.action));
        action.map(|a| match a {
            ReviewAction::Keep => "Keep this change",
            ReviewAction::Reject => "Reject this change",
        })
    });
    let notice = browser
        .notice
        .as_deref()
        .or(hovered_action)
        .or(review_status.as_deref())
        .unwrap_or(default_hint);
    buf.set_stringn(
        area.x,
        area.bottom() - 2,
        notice,
        area.width as usize,
        Style::default().fg(theme.gray),
    );
    render_buttons(browser, buf, area, &theme);
    if let Some(picker) = browser.layout_picker {
        picker.render(buf, &theme, browser.layout, browser.pointer);
    }
}

/*
Purpose: Draw only the tree rows that fit the current viewport.
Input: The tree state and its frame rectangle.
Output: Styled rows and a tree content hit area.
*/
fn render_tree(browser: &mut FileBrowserState, buf: &mut Buffer, area: Rect, theme: &Theme) {
    let focused = browser.focused && browser.focus == Focus::Tree;
    let border = Block::default()
        .borders(Borders::ALL)
        .title(" Tree ")
        .border_style(Style::default().fg(if focused { theme.path } else { theme.gray_dim }));
    let inner = border.inner(area);
    border.render(area, buf);
    browser.hits.tree = inner;
    browser.tree_scroll = browser
        .tree_scroll
        .min(browser.rows.len().saturating_sub(inner.height as usize));
    for (line, row) in browser
        .rows
        .iter()
        .skip(browser.tree_scroll)
        .take(inner.height as usize)
        .enumerate()
    {
        let index = browser.tree_scroll + line;
        let marker = if row.entry.is_directory {
            if browser.pending_directories.contains(&row.entry.path) {
                "…"
            } else if browser.expanded.contains(&row.entry.path) {
                "▾"
            } else {
                "▸"
            }
        } else if browser.copilot()
            && browser
                .review
                .hunks
                .iter()
                .any(|h| browser.root.join(&h.path) == row.entry.path)
        {
            "±"
        } else if row.entry.is_symlink {
            "@"
        } else {
            " "
        };
        let name = row
            .entry
            .path
            .file_name()
            .unwrap_or(row.entry.path.as_os_str())
            .to_string_lossy();
        let label = format!("{}{marker} {name}", "  ".repeat(row.depth.min(32)));
        let style = if index == browser.selected {
            Style::default()
                .fg(theme.text_primary)
                .bg(theme.bg_visual)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(if row.entry.is_directory {
                theme.path
            } else {
                theme.text_primary
            })
        };
        let y = inner.y + line as u16;
        buf.set_style(Rect::new(inner.x, y, inner.width, 1), style);
        buf.set_stringn(inner.x, y, label, inner.width as usize, style);
    }
}

/*
Purpose: Draw the editor choice, terminal, or read-only file preview.
Input: The current preview state and its frame rectangle.
Output: The pane content and its mouse hit area.
*/
fn render_preview(browser: &mut FileBrowserState, buf: &mut Buffer, area: Rect, theme: &Theme) {
    let focused = browser.focused && browser.focus == Focus::Preview;
    let path = browser
        .editor
        .as_ref()
        .map(|editor| &editor.path)
        .or(browser.editor_target.as_ref())
        .or(browser.preview_path.as_ref());
    let title = path
        .map(|path| {
            path.strip_prefix(&browser.root)
                .unwrap_or(path)
                .display()
                .to_string()
        })
        .unwrap_or_else(|| "Preview".into());
    let mode = browser
        .editor
        .as_ref()
        .map(|editor| editor.editor.command())
        .unwrap_or("read only");
    let border = Block::default()
        .borders(Borders::ALL)
        .title(format!(" {title} · {mode} "))
        .border_style(Style::default().fg(if focused { theme.path } else { theme.gray_dim }));
    let mut inner = border.inner(area);
    border.render(area, buf);
    if let Some(selected) = browser.editor_choice {
        browser.hits.preview = inner;
        let labels = [
            "Choose an installed editor (↑/↓, Enter; Esc cancels)",
            "Neovim (nvim)",
            "Vim (vim)",
            "nano",
        ];
        for (index, label) in labels.iter().enumerate().take(inner.height as usize) {
            let style = if index == selected + 1 {
                Style::default().fg(theme.text_primary).bg(theme.bg_visual)
            } else {
                Style::default().fg(theme.gray)
            };
            buf.set_stringn(
                inner.x,
                inner.y + index as u16,
                label,
                inner.width as usize,
                style,
            );
            if index > 0 {
                browser.hits.editor_choices[index - 1] =
                    Rect::new(inner.x, inner.y + index as u16, inner.width, 1);
            }
        }
        return;
    }
    if let Some(editor) = &mut browser.editor {
        browser.hits.preview = inner;
        if let Err(error) = editor.terminal.resize(inner.width, inner.height) {
            browser.notice = Some(format!("Could not resize editor: {error}"));
        }
        editor.terminal.render(buf, inner, focused);
        return;
    }
    let mut right = area.right().saturating_sub(1);
    if browser.is_markdown() && browser.source.is_some() {
        let label = if browser.markdown {
            "[👁 Source]"
        } else {
            "[👁 Preview]"
        };
        right = right_control(browser, buf, area, right, label, 'M', theme);
    }
    if !browser.markdown && browser.preview.is_some() {
        right_control(
            browser,
            buf,
            area,
            right,
            if browser.wrap { "[Wrap ●]" } else { "[Wrap]" },
            'W',
            theme,
        );
    }
    if let Some(notice) = &browser.preview_notice
        && inner.height > 0
    {
        buf.set_stringn(
            inner.x,
            inner.bottom() - 1,
            notice,
            inner.width as usize,
            Style::default().fg(theme.gray),
        );
        inner.height -= 1;
    }
    // Reserve space beside the diff so the buttons never cover source text.
    let labels = if inner.width >= 56 {
        ["[Keep]", "[Reject]"]
    } else if inner.width >= 16 {
        ["[✓]", "[×]"]
    } else {
        ["✓", "×"]
    };
    if !browser.markdown
        && browser.preview.is_some()
        && browser.review.selected.is_some()
        && inner.width >= 8
    {
        let width = (labels[0].width() + 1 + labels[1].width()) as u16;
        inner.width -= width + 1;
        browser.hits.hunk_margin = Rect::new(inner.right() + 1, inner.y, width, inner.height);
    }
    browser.hits.preview = inner;
    if browser.preview.is_some()
        && !browser.markdown
        && !browser.wrap
        && inner.height > 1
        && browser.max_horizontal() > 0
    {
        inner.height -= 1;
        browser.hits.preview = inner;
        browser.hits.horizontal = Rect::new(inner.x, inner.bottom(), inner.width, 1);
    }
    let max_horizontal = browser.max_horizontal();
    browser.horizontal = browser.horizontal.min(max_horizontal);
    if let Some(preview) = &mut browser.preview {
        preview.prepare_layout(inner.width, inner.height);
        browser.update_read_position();
        let preview = browser.preview.as_mut().expect("preview is present");
        if browser.hits.horizontal.width > 0 {
            let track = browser.hits.horizontal;
            let (start, length) = thumb(track.width, max_horizontal, browser.horizontal);
            for col in 0..track.width {
                let symbol = if (start..start + length).contains(&col) {
                    "━"
                } else {
                    "─"
                };
                buf.set_string(
                    track.x + col,
                    track.y,
                    symbol,
                    Style::default().fg(theme.gray_dim),
                );
            }
        }
        let pane = ListPane::new(&preview.lines)
            .horizontal_offset(if browser.markdown {
                0
            } else {
                browser.horizontal as u16
            })
            .focused(focused)
            .style(LineViewerState::list_pane_style());
        StatefulWidget::render(pane, inner, buf, &mut preview.list_state);
        render_hunk_controls(browser, buf, labels, theme);
        render_hover_action(browser, buf, theme);
    } else if inner.height > 0 {
        let label = if browser.preview_pending {
            "Loading preview…"
        } else if browser.preview_path.is_none() {
            "Select a file, then press Enter or click it"
        } else {
            "Use Open in Default App to view this file"
        };
        buf.set_stringn(
            inner.x,
            inner.y,
            label,
            inner.width as usize,
            Style::default().fg(theme.gray),
        );
    }
}

/*
Purpose: Place one pair of controls beside the first visible row of each hunk.
Input: The current list layout after wrap, scroll, and scrollbar placement.
Output: Buttons and mouse targets for the exact hunks visible in the preview.
*/
fn render_hunk_controls(
    browser: &mut FileBrowserState,
    buf: &mut Buffer,
    labels: [&str; 2],
    theme: &Theme,
) {
    let margin = browser.hits.hunk_margin;
    if margin.is_empty() || browser.review.confirm.is_some() || browser.review.decision_pending() {
        return;
    }
    let Some(view) = &browser.preview else { return };
    let list = &view.list_state;
    let mut previous = None;
    for vi in list.visible_range() {
        let owner = browser
            .row_hunks
            .get(list.to_physical(vi))
            .copied()
            .flatten()
            .map(|row| row.index);
        if owner == previous {
            continue;
        }
        previous = owner;
        let Some(hunk) = owner else { continue };
        let offset = list
            .layout()
            .virtual_y(vi)
            .saturating_sub(list.scroll_offset());
        let y = margin.y + offset as u16;
        let mut x = margin.x;
        for (label, action, color) in [
            (labels[0], ReviewAction::Keep, theme.diff_insert_fg),
            (labels[1], ReviewAction::Reject, theme.diff_delete_fg),
        ] {
            let rect = Rect::new(x, y, label.width() as u16, 1);
            let style = button_style(rect, browser.pointer, theme).fg(color);
            buf.set_string(x, y, label, style);
            browser.hits.hunk_controls.push((rect, hunk, action));
            x = rect.right().saturating_add(1);
        }
    }
}

/*
Purpose: Put the changed row's action under the pointer.
Input: The pointer cell and the list layout from this frame.
Output: One visible button and its click target, clipped to the source pane.
*/
fn render_hover_action(browser: &mut FileBrowserState, buf: &mut Buffer, theme: &Theme) {
    let Some((x, y)) = browser.pointer else {
        return;
    };
    let Some(view) = &browser.preview else { return };
    let list = &view.list_state;
    let area = browser.hits.preview;
    if !area.contains((x, y).into())
        || y - area.y >= list.viewport_height()
        || browser.review.confirm.is_some()
        || browser.review.decision_pending()
        || browser.layout_picker.is_some()
        || browser.dragging_horizontal()
        || list.is_scrollbar_dragging()
        || list.visual_mode
        || list.input_mode().is_some()
    {
        return;
    }
    let offset = list.scroll_offset() + usize::from(y - area.y);
    if offset >= list.total_height() {
        return;
    }
    let Some(vi) = list.layout().item_at_y(offset) else {
        return;
    };
    let Some(&Some(target)) = browser.row_hunks.get(list.to_physical(vi)) else {
        return;
    };
    let right = list.scrollbar_area().map_or(area.right(), |bar| {
        crate::render::scrollbar::scrollbar_grab_zone(bar).x
    });
    if x >= right {
        return;
    }
    let (label, compact, color) = match target.action {
        ReviewAction::Keep => ("[Keep]", "✓", theme.diff_insert_fg),
        ReviewAction::Reject => ("[Reject]", "×", theme.diff_delete_fg),
    };
    let label = if label.width() <= usize::from(right - area.x) {
        label
    } else {
        compact
    };
    let width = label.width() as u16;
    let left = x.saturating_sub(width / 2).clamp(area.x, right - width);
    buf.set_string(
        left,
        y,
        label,
        Style::default()
            .fg(theme.bg_base)
            .bg(color)
            .add_modifier(Modifier::BOLD),
    );
    browser.hits.hover_action = Some((Rect::new(left, y, width, 1), target));
}

/*
Purpose: Draw the actions that fit and reserve space for the close button.
Input: The browser state and the footer rectangle.
Output: Button labels and hit areas for visible buttons.
*/
fn render_buttons(browser: &mut FileBrowserState, buf: &mut Buffer, area: Rect, theme: &Theme) {
    let mut x = area.x;
    let y = area.bottom() - 1;
    let pointer = browser.pointer;
    let close_label = "[Close]";
    let mut right = if area.width >= close_label.len() as u16 {
        let close_x = area.right() - close_label.len() as u16;
        let close = Rect::new(close_x, y, close_label.len() as u16, 1);
        buf.set_string(close_x, y, close_label, button_style(close, pointer, theme));
        browser.hits.close = close;
        close_x.saturating_sub(2)
    } else {
        area.right()
    };
    if area.width >= LayoutPicker::MIN_WIDTH {
        let full_label = format!("[Layout: {}]", browser.layout.label());
        let label = if full_label.len() <= usize::from(right - area.x) {
            &full_label
        } else {
            "[Layout]"
        };
        let layout_width = label.len() as u16;
        let layout_x = right - layout_width;
        let layout = Rect::new(layout_x, y, layout_width, 1);
        buf.set_string(layout_x, y, label, button_style(layout, pointer, theme));
        browser.hits.layout = layout;
        right = layout_x.saturating_sub(2);
    }
    let all_label = if browser.show_all {
        "[Hide ignored]"
    } else {
        "[All files]"
    };
    for (label, hit) in [
        ("[Open in Default App]", &mut browser.hits.open),
        ("[Edit]", &mut browser.hits.edit),
        ("[Refresh]", &mut browser.hits.refresh),
        (all_label, &mut browser.hits.show_all),
    ] {
        let width = label.len() as u16;
        if x + width > right {
            continue;
        }
        let rect = Rect::new(x, y, width, 1);
        buf.set_string(x, y, label, button_style(rect, pointer, theme));
        *hit = rect;
        x += width + 2;
    }
}

/// Draw each button and register exactly the terminal cells occupied by its label.
fn draw_control(
    browser: &mut FileBrowserState,
    buf: &mut Buffer,
    rect: Rect,
    label: &str,
    key: char,
    theme: &Theme,
) {
    buf.set_stringn(
        rect.x,
        rect.y,
        label,
        rect.width as usize,
        button_style(rect, browser.pointer, theme),
    );
    browser.hits.controls.push((rect, key));
}

fn right_control(
    browser: &mut FileBrowserState,
    buf: &mut Buffer,
    area: Rect,
    right: u16,
    label: &str,
    key: char,
    theme: &Theme,
) -> u16 {
    let width = label.width() as u16;
    if right.saturating_sub(area.x) < width {
        return right;
    }
    let left = right - width;
    draw_control(
        browser,
        buf,
        Rect::new(left, area.y, width, 1),
        label,
        key,
        theme,
    );
    left.saturating_sub(1)
}

fn render_review_bar(
    browser: &mut FileBrowserState,
    buf: &mut Buffer,
    area: Rect,
    theme: &Theme,
) -> u16 {
    let mut x = area.x;
    let mut y = area.y;
    let scope = format!("[Scope: {}]", browser.review.scope.label());
    let buttons = if let Some(decision) = &browser.review.confirm {
        let files: std::collections::HashSet<_> = decision.hunks.iter().map(|h| &h.path).collect();
        let count = decision.hunks.len();
        let files = files.len();
        let hunks_label = if count == 1 { "hunk" } else { "hunks" };
        let files_label = if files == 1 { "file" } else { "files" };
        let label = format!("Reject {count} {hunks_label} in {files} {files_label}?");
        buf.set_stringn(
            x,
            y,
            label,
            area.width as usize,
            Style::default().fg(theme.text_primary),
        );
        y += 1;
        vec![("[Yes]", 'y'), ("[Cancel]", 'n')]
    } else if browser.markdown {
        vec![("[‹]", '['), ("[›]", ']')]
    } else {
        let mut buttons = vec![("[‹]", '['), ("[›]", ']'), (scope.as_str(), 'S')];
        match browser.review.scope {
            Scope::File => buttons.extend([("[Keep file]", 'K'), ("[Reject file]", 'X')]),
            Scope::All => buttons.extend([("[Keep all]", 'K'), ("[Reject all]", 'X')]),
            Scope::Hunk => {}
        }
        buttons
    };
    for (label, key) in buttons {
        let width = label.width() as u16;
        if x + width > area.right() {
            x = area.x;
            y += 1;
        }
        if y >= area.bottom() || width > area.width {
            break;
        }
        draw_control(browser, buf, Rect::new(x, y, width, 1), label, key, theme);
        x += width + 1;
    }
    (y - area.y + 1).min(area.height)
}

pub(super) fn thumb(width: u16, max_offset: usize, offset: usize) -> (u16, u16) {
    let width = usize::from(width);
    let content = width + max_offset;
    let length = (width * width / content.max(1)).clamp(1, width.max(1));
    let start = offset.min(max_offset) * width.saturating_sub(length) / max_offset.max(1);
    (start as u16, length as u16)
}

/// The style of a footer button: underlined and bright under the pointer.
fn button_style(rect: Rect, pointer: Option<(u16, u16)>, theme: &Theme) -> Style {
    let style = Style::default().fg(theme.command);
    match pointer {
        Some(point) if rect.contains(point.into()) => style
            .fg(theme.text_primary)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        _ => style,
    }
}
