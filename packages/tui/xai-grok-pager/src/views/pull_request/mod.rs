//! Purpose: Browse a captured PR beside the session transcript.
//! Input: A GitHub snapshot and terminal events. Output: A read-only review pane.

pub mod github;
pub(crate) mod header;
mod patch;
pub mod summary;

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Widget, Wrap},
};

use super::file_browser::{BrowserLayout, PaneFooter, PickerAction, SideDivider, button_style};
use super::file_search::line_viewer::LineViewerState;
use crate::theme::Theme;
use github::{Item, Snapshot};
use summary::{Control, Display, Summary};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Conversation,
    Files,
}

pub(crate) enum Outcome {
    Changed,
    Control(Control),
    FocusPrompt,
    AskMain,
}

#[derive(Default)]
struct Hits {
    area: Rect,
    tabs: [Rect; 2],
    refresh: Rect,
    minimize: Rect,
}

/// A session owns the snapshot, selected hunk, and workspace layout.
pub struct Viewer {
    pub summary: Summary,
    pub target: String,
    pub request_id: uuid::Uuid,
    pub data: Option<Snapshot>,
    pub message: String,
    pub(crate) layout: BrowserLayout,
    pub(crate) divider: SideDivider,
    pub(crate) column_focused: bool,
    preview_focused: bool,
    patch_preview: Option<LineViewerState>,
    footer: PaneFooter,
    pointer: Option<(u16, u16)>,
    tab: Tab,
    hits: Hits,
    selected: usize,
    part: usize,
    scroll: usize,
    first_row: usize,
    list_area: Rect,
    detail_area: Rect,
    cached_lines: Option<(u16, Vec<Line<'static>>)>,
}

impl Viewer {
    pub fn loading() -> Self {
        Self {
            summary: Summary::default(),
            target: String::new(),
            request_id: uuid::Uuid::new_v4(),
            data: None,
            message: "Loading pull request from GitHub…".into(),
            layout: BrowserLayout::Right,
            divider: SideDivider::default(),
            column_focused: true,
            preview_focused: false,
            patch_preview: None,
            footer: PaneFooter::default(),
            pointer: None,
            tab: Tab::Conversation,
            hits: Hits::default(),
            selected: 0,
            part: 0,
            scroll: 0,
            first_row: 0,
            list_area: Rect::default(),
            detail_area: Rect::default(),
            cached_lines: None,
        }
    }

    /// Purpose: Route keys to the active PR tab or return an explicit host action.
    /// Input: A key event. Output: A local change or a session action.
    pub(crate) fn key(&mut self, key: &KeyEvent) -> Outcome {
        self.footer.dismiss_picker();
        if crate::key!('L').matches(key) {
            self.set_layout(self.layout.next());
            return Outcome::Changed;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return Outcome::Control(Control::Close),
            KeyCode::Char('r') => return Outcome::Control(Control::Refresh),
            KeyCode::Char('?') if self.data.is_some() => return Outcome::AskMain,
            KeyCode::Tab if self.tab == Tab::Files && !self.preview_focused => {
                self.preview_focused = true
            }
            KeyCode::BackTab if self.preview_focused => self.preview_focused = false,
            KeyCode::Tab | KeyCode::BackTab => return Outcome::FocusPrompt,
            KeyCode::Right | KeyCode::Left if self.data.is_some() => {
                self.select_tab(if self.tab == Tab::Conversation {
                    Tab::Files
                } else {
                    Tab::Conversation
                });
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Char('[') if self.tab == Tab::Files => self.hunk(self.part.saturating_sub(1)),
            KeyCode::Char(']') if self.tab == Tab::Files => self.hunk(self.part.saturating_add(1)),
            KeyCode::PageDown => self.scroll_by(self.detail_area.height as isize),
            KeyCode::PageUp => self.scroll_by(-(self.detail_area.height as isize)),
            _ => {}
        }
        Outcome::Changed
    }

    fn move_selection(&mut self, lines: isize) {
        if self.tab == Tab::Conversation || self.preview_focused {
            self.scroll_by(lines);
        } else {
            self.select(self.selected.saturating_add_signed(lines));
        }
    }

    /// Purpose: Give the layout picker first access to pointer events above the content.
    /// Input: A pointer event inside the pane. Output: A local change or a session action.
    pub(crate) fn mouse(&mut self, mouse: &MouseEvent) -> Outcome {
        let point = (mouse.column, mouse.row).into();
        self.pointer = Some((mouse.column, mouse.row));
        match self.footer.mouse(mouse.kind, point, self.hits.area) {
            PickerAction::Select(layout) => {
                self.set_layout(layout);
                return Outcome::Changed;
            }
            PickerAction::Handled => return Outcome::Changed,
            PickerAction::Pass => {}
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            if self.footer.close.contains(point) {
                return Outcome::Control(Control::Close);
            }
            if self.hits.minimize.contains(point) {
                return Outcome::Control(Control::Minimize);
            }
            if self.hits.refresh.contains(point) {
                return Outcome::Control(Control::Refresh);
            }
            for (tab, rect) in [Tab::Conversation, Tab::Files]
                .into_iter()
                .zip(self.hits.tabs)
            {
                if rect.contains(point) {
                    self.select_tab(tab);
                    return Outcome::Changed;
                }
            }
            if self.list_area.contains(point) {
                self.preview_focused = false;
                self.select(self.first_row + usize::from(mouse.row - self.list_area.y));
            } else if self.detail_area.contains(point) {
                self.preview_focused = self.tab == Tab::Files;
            }
        }
        if matches!(
            mouse.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) {
            let lines = if mouse.kind == MouseEventKind::ScrollUp {
                -3
            } else {
                3
            };
            self.scroll_at(lines, (mouse.column, mouse.row));
        } else if self.detail_area.contains(point)
            && let Some(preview) = &mut self.patch_preview
        {
            preview.list_state.handle_mouse_event(
                mouse.kind,
                mouse.column,
                mouse.row,
                self.detail_area,
                &preview.lines,
            );
        }
        Outcome::Changed
    }

    /// Purpose: Draw the PR content and the same bottom controls as Files.
    /// Input: The pane bounds and captured snapshot. Output: A frame and pointer targets.
    pub fn render(&mut self, buf: &mut Buffer, area: Rect, theme: &Theme) {
        if self.hits.area != area {
            self.clear_pointer();
        }
        self.hits = Hits {
            area,
            ..Hits::default()
        };
        self.list_area = Rect::default();
        self.detail_area = Rect::default();
        Clear.render(area, buf);
        buf.set_style(
            area,
            Style::default().fg(theme.text_primary).bg(theme.bg_base),
        );
        if area.height < 5 || area.width < 8 {
            self.footer = PaneFooter::default();
            return;
        }
        let title = self
            .data
            .as_ref()
            .map_or("Pull request", |pr| pr.title.as_str());
        buf.set_stringn(
            area.x,
            area.y,
            title,
            usize::from(area.width),
            Style::default().fg(theme.path),
        );
        let body = Rect::new(area.x, area.y + 2, area.width, area.height - 3);
        if self.data.is_some() {
            self.render_tabs(buf, area, theme);
            let detail = if self.tab == Tab::Files {
                self.render_list(buf, body, theme)
            } else {
                body
            };
            self.render_detail(buf, detail, theme);
        } else {
            Paragraph::new(self.message.as_str())
                .wrap(Wrap { trim: false })
                .render(body, buf);
        }
        let right = self
            .footer
            .render(buf, area, self.layout, self.pointer, theme);
        let mut x = area.x;
        for (label, hit) in [
            ("[Refresh]", &mut self.hits.refresh),
            ("[-]", &mut self.hits.minimize),
        ] {
            let width = label.len() as u16;
            if x + width <= right {
                *hit = Rect::new(x, area.bottom() - 1, width, 1);
                buf.set_string(x, hit.y, label, button_style(*hit, self.pointer, theme));
                x += width + 2;
            }
        }
    }

    fn render_tabs(&mut self, buf: &mut Buffer, area: Rect, theme: &Theme) {
        let y = area.y + 1;
        let mut x = area.x;
        for (i, (tab, label)) in [(Tab::Conversation, "Conversation"), (Tab::Files, "Files")]
            .into_iter()
            .enumerate()
        {
            let width = (label.len() as u16).min(area.right().saturating_sub(x));
            if width == 0 {
                break;
            }
            let rect = Rect::new(x, y, width, 1);
            self.hits.tabs[i] = rect;
            let style = if self.tab == tab {
                Style::default()
                    .fg(theme.path)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                button_style(rect, self.pointer, theme)
            };
            buf.set_stringn(x, y, label, usize::from(width), style);
            x += width + 2;
        }
        if let Some(pr) = &self.data {
            let stats = Line::from(vec![
                Span::styled(
                    format!("+{}", pr.additions),
                    Style::default().fg(theme.accent_success),
                ),
                Span::raw(" "),
                Span::styled(
                    format!("−{}", pr.deletions),
                    Style::default().fg(theme.accent_error),
                ),
            ]);
            if stats.width() <= usize::from(area.right().saturating_sub(x)) {
                buf.set_line(
                    area.right() - stats.width() as u16,
                    y,
                    &stats,
                    stats.width() as u16,
                );
            }
        }
    }

    fn render_list(&mut self, buf: &mut Buffer, area: Rect, theme: &Theme) -> Rect {
        let [list, detail] = if area.width >= 64 {
            Layout::horizontal([
                Constraint::Length((area.width / 3).clamp(22, 36)),
                Constraint::Fill(1),
            ])
            .areas(area)
        } else {
            let rows = self.items().len().min(6) as u16;
            Layout::vertical([
                Constraint::Length((area.height / 3).min(rows + 2)),
                Constraint::Fill(1),
            ])
            .areas(area)
        };
        let border = Block::default()
            .borders(Borders::ALL)
            .title(" Changed files ")
            .border_style(
                Style::default().fg(if self.column_focused && !self.preview_focused {
                    theme.path
                } else {
                    theme.gray_dim
                }),
            );
        self.list_area = border.inner(list);
        border.render(list, buf);
        let list = self.list_area;
        let h = usize::from(list.height);
        self.first_row = self
            .first_row
            .min(self.selected)
            .max((self.selected + 1).saturating_sub(h));
        for (index, item) in self.items().iter().enumerate().skip(self.first_row).take(h) {
            let style = if self.selected == index {
                Style::default().fg(theme.path).bg(theme.bg_highlight)
            } else {
                Style::default().fg(theme.text_secondary)
            };
            buf.set_stringn(
                list.x,
                list.y + (index - self.first_row) as u16,
                &item.label,
                usize::from(list.width),
                style,
            );
        }
        detail
    }

    fn render_detail(&mut self, buf: &mut Buffer, area: Rect, theme: &Theme) {
        let [header, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
        self.detail_area = body;
        let Some(item) = self.item() else {
            Paragraph::new("No files to show. See Conversation for details.")
                .wrap(Wrap { trim: false })
                .render(area, buf);
            return;
        };
        let mut heading = item.location.clone();
        if item.parts.len() > 1 {
            heading.push_str(&format!(" · hunk {}/{}", self.part + 1, item.parts.len()));
        }
        Paragraph::new(heading)
            .style(
                Style::default()
                    .fg(theme.accent_user)
                    .add_modifier(Modifier::BOLD),
            )
            .render(header, buf);
        if body.is_empty() {
            return;
        }
        if self.tab == Tab::Files {
            if self.patch_preview.is_none() {
                self.patch_preview = Some(patch::preview(&item.label, &item.parts[self.part]));
            }
            let focused = self.column_focused && self.preview_focused;
            let preview = self.patch_preview.as_mut().expect("selected patch");
            preview.prepare_layout(body.width, body.height);
            preview.render_preview(buf, body, focused, 0);
            return;
        }
        if self
            .cached_lines
            .as_ref()
            .is_none_or(|(width, _)| *width != body.width)
        {
            let pr = self
                .data
                .as_ref()
                .expect("conversation requires a snapshot");
            let mut lines = overview_header_lines(pr, usize::from(body.width), theme);
            lines.push(Line::default());
            lines.extend(markdown_lines(&item.parts[self.part], body.width));
            append_discussion(&mut lines, &pr.discussions, body.width, theme);
            self.cached_lines = Some((body.width, lines));
        }
        let lines = &self
            .cached_lines
            .as_ref()
            .expect("cached at viewport width")
            .1;
        self.scroll = self
            .scroll
            .min(lines.len().saturating_sub(usize::from(body.height)));
        let visible = lines
            .iter()
            .skip(self.scroll)
            .take(usize::from(body.height))
            .cloned()
            .collect::<Vec<_>>();
        Paragraph::new(visible).render(body, buf);
    }

    fn items(&self) -> &[Item] {
        let Some(pr) = &self.data else {
            return &[];
        };
        match self.tab {
            Tab::Conversation => std::slice::from_ref(&pr.overview),
            Tab::Files => &pr.files,
        }
    }

    fn item(&self) -> Option<&Item> {
        self.items().get(self.selected)
    }

    fn select_tab(&mut self, tab: Tab) {
        if self.tab != tab {
            self.tab = tab;
            self.preview_focused = false;
            self.first_row = 0;
            self.select(0);
        }
    }

    fn select(&mut self, index: usize) {
        self.selected = index.min(self.items().len().saturating_sub(1));
        self.hunk(0);
    }

    fn hunk(&mut self, index: usize) {
        self.part = index.min(self.item().map_or(0, |i| i.parts.len().saturating_sub(1)));
        self.patch_preview = None;
        self.cached_lines = None;
        self.scroll = 0;
    }

    fn scroll_by(&mut self, lines: isize) {
        if let Some(preview) = &mut self.patch_preview {
            preview
                .list_state
                .scroll_lines(lines as i32, &preview.lines);
        } else {
            self.scroll = self.scroll.saturating_add_signed(lines);
        }
    }

    pub(crate) fn in_column(&self) -> bool {
        self.summary.display == Display::Column
    }

    pub(crate) fn set_display(&mut self, display: Display) {
        self.summary.display = display;
        self.summary.clear_hits();
        self.column_focused = self.in_column();
        self.preview_focused = false;
        self.divider.clear();
        self.clear_pointer();
    }

    pub(crate) fn focus_first_pane(&mut self) {
        self.column_focused = true;
        self.preview_focused = false;
    }

    pub(crate) fn contains(&self, pos: (u16, u16)) -> bool {
        self.hits.area.contains(pos.into())
    }

    pub(crate) fn clear_pointer(&mut self) -> bool {
        self.footer.dismiss_picker();
        self.pointer.take().is_some()
    }

    fn set_layout(&mut self, layout: BrowserLayout) {
        self.clear_pointer();
        self.divider.clear();
        self.layout = layout;
    }

    pub(crate) fn place_column(&mut self, area: Rect, gutter: u16) -> (Rect, Option<Rect>) {
        self.divider.place(self.layout, area, gutter)
    }

    pub(crate) fn column_hints(&self) -> Vec<crate::views::shortcuts_bar::HintItem> {
        use crate::{key, views::shortcuts_bar::HintItem};
        let destination = if self.tab == Tab::Files && !self.preview_focused {
            "preview"
        } else {
            "main chat"
        };
        let mut hints = vec![
            HintItem::new(key!(Tab), destination),
            HintItem::new(key!('L'), "layout"),
        ];
        if self.data.is_some() {
            hints.push(HintItem::paired(key!(Left), key!(Right), "tabs"));
            if self.tab == Tab::Files {
                hints.push(HintItem::paired(key!('['), key!(']'), "hunks"));
            }
            hints.push(HintItem::paired(key!(PageUp), key!(PageDown), "scroll"));
            hints.push(HintItem::new(key!('?'), "ask in main"));
        }
        hints.push(HintItem::new(key!(Esc), "close"));
        hints
    }

    pub(crate) fn scroll_at(&mut self, lines: i32, pos: (u16, u16)) {
        if self.footer.over_picker(pos.into()) {
            return;
        }
        if self.list_area.contains(pos.into()) {
            self.select(self.selected.saturating_add_signed(lines as isize));
        } else if self.detail_area.contains(pos.into()) {
            self.scroll_by(lines as isize);
        }
    }

    pub(crate) fn main_chat_excerpt(&self) -> Option<String> {
        let pr = self.data.as_ref()?;
        let item = self.item()?;
        let text = if self.tab == Tab::Conversation {
            pr.overview_context()
        } else {
            format!(
                "{}\n{}\n\n{}",
                item.label, item.location, item.parts[self.part]
            )
        };
        Some(format!(
            "{} · {} · head {} (GitHub snapshot)\n\n{text}\n",
            pr.title, pr.url, pr.head
        ))
    }
}

/// Purpose: Keep the header colors on every display row.
/// Input: A PR snapshot, the pane width, and the active theme.
/// Output: The header rows used for display and scroll limits.
fn overview_header_lines(pr: &Snapshot, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let mut checks = pr.checks.styled(theme);
    checks.push_span(" · ");
    checks.spans.extend(pr.thread_status.styled(theme).spans);
    crate::render::wrapping::word_wrap_lines(
        [pr.byline.styled(theme), pr.stats.styled(theme), checks],
        width,
    )
}

/// Render each Markdown entry separately so a comment's formatting ends at its boundary.
fn markdown_lines(text: &str, width: u16) -> Vec<Line<'static>> {
    use crate::scrollback::blocks::markdown_content::MarkdownContent;
    MarkdownContent::new_with_table_width(text.to_owned(), Some(usize::from(width)))
        .output(usize::from(width))
        .lines
        .into_iter()
        .map(|line| line.content)
        .collect()
}

/// Purpose: Show each comment after the preceding entry in the captured timeline.
/// Input: Ordered discussion entries and the pane width. Output: Styled, wrapped rows.
fn append_discussion(lines: &mut Vec<Line<'static>>, entries: &[Item], width: u16, theme: &Theme) {
    let style = Style::default()
        .fg(theme.accent_user)
        .add_modifier(Modifier::BOLD);
    for entry in entries {
        lines.push(Line::default());
        let (kind, _) = entry.label.split_once(" · ").unwrap_or((&entry.label, ""));
        let outdated = matches!(kind, "Open" | "Resolved") && entry.label.ends_with(" (outdated)");
        let status = if outdated { " (outdated)" } else { "" };
        let heading = format!("{kind}{status} · {}", entry.location);
        for line in textwrap::wrap(&heading, usize::from(width)) {
            lines.push(Line::styled(line.into_owned(), style));
        }
        for part in &entry.parts {
            lines.extend(markdown_lines(part, width));
        }
    }
}
