//! Purpose: Display source text, agent edits, and rendered Markdown in Files.
//! Input: A bounded file preview and the pending agent edits.
//! Output: Styled rows, source line numbers, and their associated hunks.

use super::{FileBrowserState, HunkAction, ReviewAction, fs::TextPreview};
use crate::clipboard::SystemClipboard;
use crate::views::file_search::line_viewer::{LineViewerState, SourceLine};
use crate::views::list_pane::{ListItem, WrapMode};
use std::path::Path;
use xai_grok_shell::extensions::hunk_tracker::ReviewHunk;

impl FileBrowserState {
    pub(super) fn is_markdown(&self) -> bool {
        self.preview_path
            .as_deref()
            .and_then(Path::extension)
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["md", "markdown", "mdown", "mkd"]
                    .iter()
                    .any(|e| ext.eq_ignore_ascii_case(e))
            })
    }

    pub(super) fn toggle_markdown(&mut self) {
        if self.is_markdown() && self.source.is_some() {
            self.markdown = !self.markdown;
            self.rebuild_preview();
        }
    }

    pub(super) fn toggle_wrap(&mut self) {
        if self.markdown {
            return;
        }
        self.restore_line = self.reading_line();
        self.jump_to_hunk = self
            .preview
            .as_ref()
            .and_then(|p| p.list_state.selected_index())
            .and_then(|i| self.row_hunks.get(i).copied().flatten())
            .is_some_and(|row| Some(row.index) == self.review.selected);
        self.wrap = !self.wrap;
        self.horizontal = 0;
        if let Some(preview) = &mut self.preview {
            preview.list_state.set_wrap_mode(if self.wrap {
                WrapMode::Wrap
            } else {
                WrapMode::NoWrap
            });
        }
    }

    pub(super) fn reading_line(&self) -> Option<usize> {
        let preview = self.preview.as_ref()?;
        let top = preview.list_state.visible_range().start;
        preview
            .lines
            .get(preview.list_state.to_physical(top))?
            .line_number()
    }

    pub(super) fn rebuild_preview(&mut self) {
        self.cancel_hover_click();
        self.hits.hunk_controls.clear();
        let Some(path) = self.preview_path.as_deref() else {
            return;
        };
        self.restore_line = self.reading_line().or(self.restore_line);
        let relative = path.strip_prefix(&self.root).ok();
        let hunks: Vec<_> = self
            .review
            .hunks
            .iter()
            .enumerate()
            .filter(|(_, h)| self.copilot() && relative == Some(h.path.as_path()))
            .collect();
        self.row_hunks.clear();
        let mut preview = if self.markdown
            && let Some(source) = &self.source
        {
            LineViewerState::open_markdown_content(path.to_owned(), source.text.clone(), None)
                .unwrap_or_else(|| LineViewerState::from_source_lines(path, vec![], None))
        } else {
            if self.source.is_none() && !hunks.iter().any(|(_, h)| h.line_info.new_start == 0) {
                self.preview = None;
                return;
            }
            let (rows, owners) = inline_rows(self.source.as_ref(), &hunks);
            self.row_hunks = owners;
            self.max_line_width = rows
                .iter()
                .map(|r| r.content().width() + r.prefix().map_or(0, |p| p.width()))
                .max()
                .unwrap_or(0);
            let mut preview = LineViewerState::from_source_lines(path, rows, None);
            preview.list_state.set_wrap_mode(if self.wrap {
                WrapMode::Wrap
            } else {
                WrapMode::NoWrap
            });
            preview
        };
        preview
            .list_state
            .set_clipboard_provider(Box::new(SystemClipboard));
        self.preview = Some(preview);
    }

    pub(super) fn update_read_position(&mut self) {
        let Some(view) = &mut self.preview else {
            return;
        };
        if self.jump_to_hunk {
            if let Some(index) = self
                .row_hunks
                .iter()
                .position(|row| row.is_some_and(|r| Some(r.index) == self.review.selected))
            {
                view.list_state.select_at(index, &view.lines);
                let offset = view.list_state.layout().virtual_y(index).saturating_sub(2);
                view.list_state.set_scroll_offset(
                    offset.min(
                        view.list_state
                            .total_height()
                            .saturating_sub(usize::from(self.hits.preview.height)),
                    ),
                );
                self.jump_to_hunk = false;
                self.restore_line = None;
            }
        } else if let Some(line) = self.restore_line.take()
            && let Some(index) = view
                .lines
                .iter()
                .position(|item| item.line_number() == Some(line))
        {
            let offset = view.list_state.layout().virtual_y(index);
            view.list_state.set_scroll_offset(offset);
        }
    }

    pub(super) fn max_horizontal(&self) -> usize {
        let area = self.hits.preview;
        let has_scrollbar = self.preview.as_ref().is_some_and(|preview| {
            let bar_height = preview.list_state.bottom_bar_height(area.height);
            preview.lines.len() > usize::from(area.height.saturating_sub(bar_height))
        });
        let gutter = if has_scrollbar {
            crate::render::scrollbar::SCROLLBAR_TOTAL_COLS
        } else {
            0
        };
        self.max_line_width
            .saturating_sub(usize::from(area.width.saturating_sub(gutter)))
    }

    pub(crate) fn pan(&mut self, columns: isize) {
        self.cancel_hover_click();
        if !self.wrap && !self.markdown {
            self.horizontal = self
                .horizontal
                .saturating_add_signed(columns)
                .min(self.max_horizontal());
        }
    }
}

/// Purpose: Insert removed lines and mark added lines at their current file positions.
/// Input: The bounded source text and the ordered hunks for this file.
/// Output: Preview rows and the hunk action for each changed row.
fn inline_rows(
    source: Option<&TextPreview>,
    hunks: &[(usize, &ReviewHunk)],
) -> (Vec<SourceLine>, Vec<Option<HunkAction>>) {
    let lines = source.map_or(&[][..], |s| s.lines.as_slice());
    let mut rows = Vec::new();
    let mut owners = Vec::new();
    let mut cursor = 0;
    let mut push = |mut line: SourceLine, owner: Option<HunkAction>| {
        let marker = match owner.map(|target| target.action) {
            Some(ReviewAction::Keep) => '+',
            Some(ReviewAction::Reject) => '−',
            None => ' ',
        };
        line.browser_row(rows.len(), (!hunks.is_empty()).then_some(marker));
        rows.push(line);
        owners.push(owner);
    };
    for &(index, hunk) in hunks {
        let start = hunk.line_info.new_start.saturating_sub(1).min(lines.len());
        while cursor < start {
            push(lines[cursor].clone(), None);
            cursor += 1;
        }
        let digits = (hunk.line_info.old_start + hunk.line_info.old_count)
            .max(lines.len())
            .to_string()
            .len();
        if let Some(old) = &hunk.old_text {
            for (n, text) in old.lines().take(super::fs::MAX_PREVIEW_LINES).enumerate() {
                push(
                    SourceLine::removed(
                        hunk.line_info.old_start + n,
                        super::fs::bounded_line(text),
                        digits,
                    ),
                    Some(HunkAction {
                        index,
                        action: ReviewAction::Reject,
                    }),
                );
            }
        }
        for (n, text) in hunk
            .new_text
            .lines()
            .take(super::fs::MAX_PREVIEW_LINES)
            .enumerate()
        {
            let line_number = hunk.line_info.new_start + n;
            let line = lines
                .get(line_number.saturating_sub(1))
                .filter(|l| l.search_text() == text)
                .cloned()
                .unwrap_or_else(|| {
                    SourceLine::removed(line_number, super::fs::bounded_line(text), digits)
                });
            push(
                line,
                Some(HunkAction {
                    index,
                    action: ReviewAction::Keep,
                }),
            );
        }
        cursor = (start + hunk.line_info.new_count).min(lines.len());
    }
    for line in &lines[cursor..] {
        push(line.clone(), None);
    }
    (rows, owners)
}
