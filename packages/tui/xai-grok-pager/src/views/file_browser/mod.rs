/*
Purpose: Maintain a lazy file tree and a read-only source preview.
Input: Keyboard events, mouse events, and results from the file worker.
Output: View state and explicit requests for host actions.
*/

mod fs;
mod layout;
mod layout_picker;
mod preview;
mod render;
mod review;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use xai_grok_shell::extensions::hunk_tracker::ReviewAction;

use super::file_search::line_viewer::LineViewerState;
use super::terminal_pane::TerminalPane;
use fs::{Entry, Request, Response};
pub(crate) use layout::{BrowserLayout, SideDivider};
pub(crate) use layout_picker::{PaneFooter, PickerAction, button_style};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Tree,
    Preview,
}

pub(crate) enum BrowserAction {
    Changed,
    Close,
    FocusPrompt,
    OpenDefault(PathBuf),
    Edit { path: PathBuf, editor: Editor },
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Editor {
    Neovim,
    Vim,
    Nano,
}

impl Editor {
    pub(crate) fn command(self) -> &'static str {
        match self {
            Self::Neovim => "nvim",
            Self::Vim => "vim",
            Self::Nano => "nano",
        }
    }
}

const EDITORS: [Editor; 3] = [Editor::Neovim, Editor::Vim, Editor::Nano];

struct EditorPane {
    terminal: TerminalPane,
    path: PathBuf,
    editor: Editor,
}

#[derive(Clone)]
struct TreeRow {
    entry: Entry,
    depth: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HunkAction {
    index: usize,
    action: ReviewAction,
}

#[derive(Default)]
struct HitAreas {
    area: Rect,
    tree: Rect,
    preview: Rect,
    open: Rect,
    edit: Rect,
    refresh: Rect,
    show_all: Rect,

    editor_choices: [Rect; 3],
    controls: Vec<(Rect, char)>,
    hover_action: Option<(Rect, HunkAction)>,
    horizontal: Rect,
}

/*
Purpose: Keep browser state for one agent session.
Input: The session directory. File reads use a dedicated worker.
Output: A reusable tree and preview that do not alter the prompt draft.
*/
pub struct FileBrowserState {
    pub(crate) visible: bool,
    pub(crate) focused: bool,
    root: PathBuf,
    layout: BrowserLayout,
    pub(crate) divider: SideDivider,
    tree_collapsed: bool,
    focus: Focus,
    show_all: bool,
    expanded: HashSet<PathBuf>,
    directories: HashMap<PathBuf, Vec<Entry>>,
    pending_directories: HashSet<PathBuf>,
    rows: Vec<TreeRow>,
    selected: usize,
    tree_scroll: usize,
    preview_path: Option<PathBuf>,
    preview: Option<LineViewerState>,
    source: Option<fs::TextPreview>,
    review: review::Review,
    row_hunks: Vec<Option<HunkAction>>,
    jump_to_hunk: bool,
    restore_line: Option<usize>,
    wrap: bool,
    markdown: bool,
    horizontal: usize,
    max_line_width: usize,
    drag_offset: Option<u16>,
    preview_notice: Option<String>,
    notice: Option<String>,
    epoch: u64,
    preview_generation: u64,
    preview_pending: bool,
    requests: Sender<Request>,
    responses: Receiver<Response>,
    hits: HitAreas,
    /// The mouse pointer cell from the last move over the browser, for the
    /// hover style of the buttons.
    pointer: Option<(u16, u16)>,
    footer: PaneFooter,
    pressed_action: Option<(Position, HunkAction)>,
    editor: Option<EditorPane>,
    editor_choice: Option<usize>,
    editor_target: Option<PathBuf>,
    preferred_editor: usize,
}

impl FileBrowserState {
    /*
    Purpose: Start one file worker and request the root directory.
    Input: The session directory.
    Output: An empty browser that can accept the first directory result.
    */
    pub(crate) fn new(root: &Path) -> std::io::Result<Self> {
        let (requests, request_rx) = mpsc::channel();
        let (response_tx, responses) = mpsc::channel();
        std::thread::Builder::new()
            .name("file-browser".into())
            .spawn(move || fs::run(request_rx, response_tx))?;
        let mut browser = Self {
            visible: true,
            focused: true,
            root: root.to_path_buf(),
            layout: BrowserLayout::default(),
            divider: SideDivider::default(),
            tree_collapsed: false,
            focus: Focus::Tree,
            show_all: false,
            expanded: HashSet::from([root.to_path_buf()]),
            directories: HashMap::new(),
            pending_directories: HashSet::new(),
            rows: Vec::new(),
            selected: 0,
            tree_scroll: 0,
            preview_path: None,
            preview: None,
            source: None,
            review: review::Review::default(),
            row_hunks: Vec::new(),
            jump_to_hunk: false,
            restore_line: None,
            wrap: false,
            markdown: false,
            horizontal: 0,
            max_line_width: 0,
            drag_offset: None,
            preview_notice: None,
            notice: None,
            epoch: 0,
            preview_generation: 0,
            preview_pending: false,
            requests,
            responses,
            hits: HitAreas::default(),
            pointer: None,
            footer: PaneFooter::default(),
            pressed_action: None,
            editor: None,
            editor_choice: None,
            editor_target: None,
            preferred_editor: 0,
        };
        browser.rebuild_rows();
        browser.load_directory(root);
        Ok(browser)
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn layout(&self) -> BrowserLayout {
        self.layout
    }

    fn set_layout(&mut self, layout: BrowserLayout) {
        self.clear_pointer();
        self.divider.clear();
        self.layout = layout;
        self.notice = Some(format!("Files layout: {}", self.layout.label()));
    }

    pub(crate) fn needs_tick(&self) -> bool {
        self.review_request_pending()
            || !self.pending_directories.is_empty()
            || self.preview_pending
            || self.editor.is_some()
            || self
                .preview
                .as_ref()
                .is_some_and(|preview| preview.list_state.needs_tick())
    }

    /*
    Purpose: Apply completed reads without an old request replacing a new selection.
    Input: The worker responses that are ready now.
    Output: True when the browser needs a new frame.
    */
    pub(crate) fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(editor) = &mut self.editor {
            changed |= editor.terminal.poll();
            if let Some(error) = editor.terminal.error.take() {
                self.notice = Some(format!("Editor terminal: {error}"));
                changed = true;
            }
            if !editor.terminal.is_running() {
                let path = editor.path.clone();
                let status = editor.terminal.exit_code.unwrap_or(1);
                self.notice = Some(format!("{} exited ({status})", editor.editor.command()));
                self.editor = None;
                self.open_preview(&path);
                changed = true;
            }
        }
        while let Ok(response) = self.responses.try_recv() {
            match response {
                Response::Directory {
                    path,
                    epoch,
                    result,
                } if epoch == self.epoch => {
                    self.pending_directories.remove(&path);
                    match result {
                        Ok(entries) => {
                            self.directories.insert(path, entries);
                        }
                        Err(_)
                            if self.copilot()
                                && self
                                    .review
                                    .hunks
                                    .iter()
                                    .any(|h| self.root.join(&h.path).starts_with(&path)) =>
                        {
                            // A deleted directory can still contain reviewable files.
                            self.directories.insert(path, Vec::new());
                        }
                        Err(error) => {
                            self.expanded.remove(&path);
                            self.notice = Some(format!("{}: {error}", path.display()));
                        }
                    }
                    self.rebuild_rows();
                    changed = true;
                }
                Response::Preview {
                    path,
                    generation,
                    result,
                } if generation == self.preview_generation
                    && self.preview_path.as_ref() == Some(&path) =>
                {
                    self.preview_pending = false;
                    match result {
                        Ok(data) => {
                            let truncated = data.is_truncated;
                            self.source = Some(data);
                            self.rebuild_preview();
                            self.preview_notice = truncated.then(|| {
                                "Preview truncated; open the file for its full content".into()
                            });
                        }
                        Err(error) => {
                            self.rebuild_preview();
                            self.preview_notice = Some(if self.preview.is_some() {
                                "Deleted file".into()
                            } else {
                                error
                            });
                        }
                    }
                    changed = true;
                }
                _ => {}
            }
        }
        if let Some(preview) = &mut self.preview {
            changed |= preview.list_state.tick();
        }
        changed
    }

    /*
    Purpose: Route browser keys without a write path to the file.
    Input: A key event while the tree or preview has focus.
    Output: A host action, or a request to redraw the browser.
    */
    pub(crate) fn handle_key(&mut self, key: &KeyEvent) -> BrowserAction {
        self.cancel_hover_click();
        self.footer.dismiss_picker();
        if self.editor_choice.is_some() {
            return self.handle_editor_choice(key);
        }
        if self.terminal_has_focus() {
            if key.code == KeyCode::Char(']') && key.modifiers == KeyModifiers::CONTROL {
                self.tree_collapsed = false;
                self.focus = Focus::Tree;
            } else if let Some(editor) = &mut self.editor
                && let Err(error) = editor.terminal.handle_input(&Event::Key(*key))
            {
                self.notice = Some(error.to_string());
            }
            return BrowserAction::Changed;
        }
        if self.focus == Focus::Preview
            && let Some(preview) = &mut self.preview
            && preview.list_state.input_mode().is_some()
        {
            preview.list_state.handle_key_event(key, &preview.lines);
            return BrowserAction::Changed;
        }
        if self.review.confirm.is_some() {
            match key.code {
                KeyCode::Char('y') | KeyCode::Enter => self.confirm_review(true),
                KeyCode::Char('n') | KeyCode::Esc => self.confirm_review(false),
                _ => {}
            }
            return BrowserAction::Changed;
        }
        if self.focus == Focus::Preview
            && !self.wrap
            && !self.markdown
            && key.modifiers.is_empty()
            && matches!(key.code, KeyCode::Left | KeyCode::Right)
        {
            self.pan(if key.code == KeyCode::Left { -4 } else { 4 });
            return BrowserAction::Changed;
        }
        if let KeyCode::Char(ch) = key.code
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
            && self.control(ch)
        {
            return BrowserAction::Changed;
        }
        if key.code == KeyCode::Tab && key.modifiers.is_empty() {
            if self.focus == Focus::Tree {
                self.focus = Focus::Preview;
                return BrowserAction::Changed;
            }
            return BrowserAction::FocusPrompt;
        }
        if key.code == KeyCode::BackTab {
            if self.focus == Focus::Preview && !self.tree_collapsed {
                self.focus = Focus::Tree;
                return BrowserAction::Changed;
            }
            return BrowserAction::FocusPrompt;
        }
        if crate::key!('L').matches(key) {
            self.set_layout(self.layout.next());
            return BrowserAction::Changed;
        }
        if key.modifiers.is_empty() {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => return BrowserAction::Close,
                KeyCode::Char('o') => {
                    if let Some(path) = self.action_path() {
                        return BrowserAction::OpenDefault(path);
                    }
                }
                KeyCode::Char('r') => self.refresh(),
                KeyCode::Char('e') => self.choose_editor(),
                KeyCode::Char('.') => {
                    self.show_all = !self.show_all;
                    self.refresh();
                }
                _ => {}
            }
        }
        match self.focus {
            Focus::Tree
                if matches!(key.code, KeyCode::Enter | KeyCode::Char(' '))
                    && key.modifiers.is_empty() =>
            {
                return self.activate_selected();
            }
            Focus::Tree => self.handle_tree_key(key),
            Focus::Preview => {
                if let Some(preview) = &mut self.preview {
                    preview.list_state.handle_key_event(key, &preview.lines);
                    self.sync_hunk_cursor();
                }
            }
        }
        BrowserAction::Changed
    }

    /*
    Purpose: Keep mouse actions inside the rectangles from the last browser frame.
    Input: A mouse event and terminal coordinates.
    Output: The action for a button, tree entry, or preview.
    */
    pub(crate) fn handle_mouse(
        &mut self,
        kind: MouseEventKind,
        column: u16,
        row: u16,
    ) -> BrowserAction {
        let point = (column, row).into();
        let left_click = kind == MouseEventKind::Down(MouseButton::Left);
        if left_click {
            self.focused = true;
        }
        if matches!(
            kind,
            MouseEventKind::Moved | MouseEventKind::Drag(MouseButton::Left)
        ) || left_click
        {
            self.pointer = Some((column, row));
        }
        let pressed = self.pressed_action.take();
        if self.handle_layout_mouse(kind, point) {
            return BrowserAction::Changed;
        }
        if let Some((rect, target)) = self.hits.hover_action
            && rect.contains(point)
            && self.review.confirm.is_none()
        {
            if left_click {
                self.focus = Focus::Preview;
                self.pressed_action = Some((point, target));
                return BrowserAction::Changed;
            }
            if kind == MouseEventKind::Up(MouseButton::Left) && pressed == Some((point, target)) {
                self.review.selected = Some(target.index);
                self.decide(target.action, review::Scope::Hunk);
                self.cancel_hover_click();
                return BrowserAction::Changed;
            }
        }
        if self.hits.horizontal.contains(point) && left_click
            || self.drag_offset.is_some() && kind == MouseEventKind::Drag(MouseButton::Left)
        {
            let track = self.hits.horizontal;
            let (start, length) =
                render::thumb(track.width, self.max_horizontal(), self.horizontal);
            let col = column.saturating_sub(track.x);
            let grab = *self.drag_offset.get_or_insert_with(|| {
                if (start..start + length).contains(&col) {
                    col - start
                } else {
                    length / 2
                }
            });
            let travel = track.width.saturating_sub(length).max(1);
            self.horizontal = usize::from(col.saturating_sub(grab).min(travel))
                * self.max_horizontal()
                / usize::from(travel);
            return BrowserAction::Changed;
        }
        if matches!(kind, MouseEventKind::Up(_) | MouseEventKind::Down(_)) {
            self.drag_offset = None;
        }
        if self.editor.is_none()
            && self.hits.preview.contains(point)
            && matches!(
                kind,
                MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight
            )
        {
            self.pan(if kind == MouseEventKind::ScrollLeft {
                -4
            } else {
                4
            });
            return BrowserAction::Changed;
        }
        if left_click {
            if let Some(key) = self
                .hits
                .controls
                .iter()
                .find(|(r, _)| r.contains(point))
                .map(|(_, key)| *key)
            {
                if self.review.confirm.is_none() || matches!(key, 'y' | 'n') {
                    self.control(key);
                }
                return BrowserAction::Changed;
            }
            if self.review.confirm.is_some() {
                return BrowserAction::Changed;
            }
            if self.footer.close.contains(point) {
                return BrowserAction::Close;
            }
            if self.editor_choice.is_some() {
                if let Some(index) = self
                    .hits
                    .editor_choices
                    .iter()
                    .position(|area| area.contains(point))
                {
                    self.editor_choice = Some(index);
                    return self
                        .handle_editor_choice(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
                return BrowserAction::Changed;
            }
            if self.hits.open.contains(point)
                && let Some(path) = self.action_path()
            {
                return BrowserAction::OpenDefault(path);
            }
            if self.hits.edit.contains(point) {
                self.choose_editor();
            } else if self.hits.refresh.contains(point) {
                self.refresh();
            } else if self.hits.show_all.contains(point) {
                self.show_all = !self.show_all;
                self.refresh();
            } else if self.hits.tree.contains(point) {
                self.focus = Focus::Tree;
                let index = self.tree_scroll + (row - self.hits.tree.y) as usize;
                if index < self.rows.len() {
                    self.selected = index;
                    return self.activate_selected();
                }
            } else if self.hits.preview.contains(point) {
                self.focus = Focus::Preview;
            }
        }
        if self.hits.preview.contains(point) {
            if let Some(editor) = &mut self.editor {
                let mouse = MouseEvent {
                    kind,
                    column: column - self.hits.preview.x,
                    row: row - self.hits.preview.y,
                    modifiers: KeyModifiers::NONE,
                };
                if let Err(error) = editor.terminal.handle_input(&Event::Mouse(mouse)) {
                    self.notice = Some(error.to_string());
                }
            } else if self.editor_choice.is_none()
                && let Some(preview) = &mut self.preview
            {
                preview.list_state.handle_mouse_event(
                    kind,
                    column,
                    row,
                    self.hits.preview,
                    &preview.lines,
                );
                if kind == MouseEventKind::Down(MouseButton::Left) {
                    self.sync_hunk_cursor();
                }
            }
        }
        BrowserAction::Changed
    }

    /*
    Purpose: Keep the picker open as the pointer crosses from the button to a choice.
    Input: The mouse event and its screen position.
    Output: True when the button or the picker owns the event.
    */
    fn handle_layout_mouse(&mut self, kind: MouseEventKind, point: Position) -> bool {
        match self.footer.mouse(kind, point, self.hits.area) {
            PickerAction::Pass => false,
            PickerAction::Handled => true,
            PickerAction::Select(layout) => {
                self.set_layout(layout);
                true
            }
        }
    }

    fn control(&mut self, key: char) -> bool {
        match key {
            'C' => self.toggle_copilot(),
            'T' => {
                self.tree_collapsed = self.shows_tree(self.hits.area.width);
                self.focus_first_pane();
            }
            'W' if self.editor.is_none() => self.toggle_wrap(),
            'M' if self.editor.is_none() => self.toggle_markdown(),
            '[' | ']' if self.copilot() => self.navigate_review(key == ']'),
            'S' if self.copilot() => self.cycle_scope(),
            'K' | 'X' if self.copilot() && !self.markdown => {
                let action = if key == 'K' {
                    ReviewAction::Keep
                } else {
                    ReviewAction::Reject
                };
                self.decide(action, self.review.scope);
            }
            'y' | 'n' if self.review.confirm.is_some() => self.confirm_review(key == 'y'),
            _ => return false,
        }
        true
    }

    fn sync_hunk_cursor(&mut self) {
        if self.markdown {
            return;
        }
        if let Some(index) = self
            .preview
            .as_ref()
            .and_then(|p| p.list_state.selected_index())
            && let Some(Some(hunk)) = self.row_hunks.get(index)
        {
            self.review.selected = Some(hunk.index);
        }
    }

    pub(crate) fn handles_shift_wheel(&self, col: u16, row: u16) -> bool {
        self.editor.is_none()
            && !self.markdown
            && !self.wrap
            && !self.footer.over_picker((col, row).into())
            && self.hits.preview.contains((col, row).into())
    }

    pub(crate) fn dragging_horizontal(&self) -> bool {
        self.drag_offset.is_some()
    }

    pub(crate) fn has_mouse_capture(&self) -> bool {
        self.dragging_horizontal() || self.pressed_action.is_some()
    }

    pub(crate) fn handle_divider_mouse(&mut self, mouse: &MouseEvent) -> bool {
        let point = (mouse.column, mouse.row).into();
        if self.dragging_horizontal() || !self.divider.handle_mouse(self.layout, mouse.kind, point)
        {
            return false;
        }
        self.cancel_hover_click();
        self.footer.dismiss_picker();
        self.pointer = Some((mouse.column, mouse.row));
        true
    }

    /// Forget the pointer when it leaves the browser. Returns true when a
    /// button loses its hover style.
    pub(crate) fn clear_pointer(&mut self) -> bool {
        self.cancel_hover_click();
        self.footer.dismiss_picker();
        self.pointer.take().is_some()
    }

    fn cancel_hover_click(&mut self) {
        self.pressed_action = None;
        self.hits.hover_action = None;
    }

    pub(crate) fn contains(&self, column: u16, row: u16) -> bool {
        self.hits.area.contains((column, row).into())
    }

    fn shows_tree(&self, width: u16) -> bool {
        !self.tree_collapsed && (width >= render::SPLIT_MIN_WIDTH || self.focus == Focus::Tree)
    }

    pub(crate) fn focus_first_pane(&mut self) {
        self.focused = true;
        self.focus = if self.tree_collapsed {
            Focus::Preview
        } else {
            Focus::Tree
        };
        self.editor_choice = None;
        self.editor_target = None;
    }

    pub(crate) fn handle_paste(&mut self, text: &str) {
        if self.terminal_has_focus()
            && let Some(editor) = &mut self.editor
        {
            if let Err(error) = editor.terminal.handle_input(&Event::Paste(text.into())) {
                self.notice = Some(error.to_string());
            }
            return;
        }
        if self.focus == Focus::Preview
            && let Some(preview) = &mut self.preview
        {
            preview.list_state.handle_paste(text, &preview.lines);
        }
    }

    pub(crate) fn handle_scroll(&mut self, lines: i32, column: u16, row: u16) {
        self.cancel_hover_click();
        if self.footer.over_picker((column, row).into()) {
            return;
        }
        if self.hits.tree.contains((column, row).into()) {
            let max_scroll = self
                .rows
                .len()
                .saturating_sub(self.hits.tree.height as usize);
            self.tree_scroll = self
                .tree_scroll
                .saturating_add_signed(lines as isize)
                .min(max_scroll);
        } else if self.hits.preview.contains((column, row).into()) {
            if let Some(editor) = &mut self.editor {
                let kind = if lines > 0 {
                    MouseEventKind::ScrollDown
                } else {
                    MouseEventKind::ScrollUp
                };
                let mouse = MouseEvent {
                    kind,
                    column: column - self.hits.preview.x,
                    row: row - self.hits.preview.y,
                    modifiers: KeyModifiers::NONE,
                };
                for _ in 0..lines.unsigned_abs().min(20) {
                    if let Err(error) = editor.terminal.handle_input(&Event::Mouse(mouse)) {
                        self.notice = Some(error.to_string());
                        break;
                    }
                }
            } else if let Some(preview) = &mut self.preview {
                preview.list_state.scroll_lines(lines, &preview.lines);
            }
        }
    }

    pub(crate) fn render(&mut self, buf: &mut Buffer, area: Rect) {
        render::render(self, buf, area);
        self.divider.render(buf, self.pointer);
    }

    pub(crate) fn set_notice(&mut self, notice: String) {
        self.notice = Some(notice);
    }

    /*
    Purpose: Describe the keys that the current browser surface consumes.
    Input: The current editor, chooser, and focus state.
    Output: Shortcut hints for the shared footer.
    */
    pub(crate) fn shortcut_hints(&self) -> Vec<crate::views::shortcuts_bar::HintItem> {
        use crate::views::shortcuts_bar::HintItem;
        if self.terminal_has_focus() {
            return vec![
                HintItem::new(crate::key!(']', CONTROL), "tree"),
                HintItem::new(crate::key!(Esc), "editor key"),
            ];
        }
        if self.editor_choice.is_some() {
            return vec![
                HintItem::new(crate::key!(Enter), "open editor"),
                HintItem::new(crate::key!(Esc), "cancel"),
            ];
        }
        if self.focus == Focus::Preview
            && self
                .preview
                .as_ref()
                .is_some_and(|preview| preview.list_state.input_mode().is_some())
        {
            return vec![
                HintItem::new(crate::key!(Enter), "confirm"),
                HintItem::new(crate::key!(Esc), "back to preview"),
            ];
        }
        vec![
            HintItem::new(crate::key!('C'), "copilot"),
            HintItem::new(crate::key!('T'), "toggle tree"),
            HintItem::new(crate::key!('W'), "wrap"),
            HintItem::new(crate::key!(Tab), "next pane"),
            HintItem::new(crate::key!('e'), "edit"),
            HintItem::new(crate::key!('o'), "default app"),
            HintItem::new(crate::key!('L'), "layout"),
            HintItem::new(crate::key!(Esc), "close files"),
        ]
    }

    pub(crate) fn terminal_has_focus(&self) -> bool {
        self.focused
            && self.focus == Focus::Preview
            && self.editor.is_some()
            && self.editor_choice.is_none()
    }

    pub(crate) fn has_editor(&self) -> bool {
        self.editor.is_some()
    }

    /*
    Purpose: Start the selected editor on a regular file.
    Input: A file path and the selected editor.
    Output: An editor pane, or the launch error.
    */
    pub(crate) fn start_editor(&mut self, path: &Path, editor: Editor) -> anyhow::Result<()> {
        anyhow::ensure!(
            std::fs::metadata(path)?.is_file(),
            "Select a regular file to edit"
        );
        let full_path = dunce::canonicalize(path)?;
        let mut args = Vec::new();
        // macOS also ships Pico as `nano`; it takes the absolute path directly.
        if !matches!(editor, Editor::Nano) {
            args.push(std::ffi::OsStr::new("--"));
        }
        args.push(full_path.as_os_str());
        let terminal = TerminalPane::spawn(
            editor.command(),
            &args,
            &self.root,
            self.hits.preview.width.max(20),
            self.hits.preview.height.max(5),
        )?;
        self.editor = Some(EditorPane {
            terminal,
            path: path.to_path_buf(),
            editor,
        });
        self.focus = Focus::Preview;
        self.focused = true;
        self.notice = None;
        Ok(())
    }

    fn choose_editor(&mut self) {
        if self.editor.is_some() {
            self.focus = Focus::Preview;
        } else if self.focus == Focus::Tree
            && self
                .rows
                .get(self.selected)
                .is_some_and(|row| row.entry.is_directory)
        {
            self.notice = Some("Select a file to edit".into());
        } else if let Some(path) = self.action_path() {
            self.editor_target = Some(path);
            self.editor_choice = Some(self.preferred_editor);
            self.focus = Focus::Preview;
        }
    }

    /*
    Purpose: Move the editor choice or confirm the stored file target.
    Input: The chooser key event.
    Output: A launch request or an updated chooser.
    */
    fn handle_editor_choice(&mut self, key: &KeyEvent) -> BrowserAction {
        let selected = self.editor_choice.expect("editor chooser is open");
        match key.code {
            KeyCode::Esc => {
                self.editor_choice = None;
                self.editor_target = None;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.editor_choice = Some(selected.saturating_sub(1))
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.editor_choice = Some((selected + 1).min(EDITORS.len() - 1))
            }
            KeyCode::Enter => {
                self.editor_choice = None;
                self.preferred_editor = selected;
                if let Some(path) = self.editor_target.take() {
                    return BrowserAction::Edit {
                        path,
                        editor: EDITORS[selected],
                    };
                }
            }
            _ => {}
        }
        BrowserAction::Changed
    }

    /*
    Purpose: Navigate the visible rows and expand only the requested directory.
    Input: A key event while the tree has focus.
    Output: The new tree selection or a preview request.
    */
    fn handle_tree_key(&mut self, key: &KeyEvent) {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            return;
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.select(self.selected.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.select(self.selected + 1),
            KeyCode::Home | KeyCode::Char('g') => self.select(0),
            KeyCode::End | KeyCode::Char('G') => self.select(self.rows.len().saturating_sub(1)),
            KeyCode::PageDown => self.select(self.selected + self.hits.tree.height.max(1) as usize),
            KeyCode::PageUp => self.select(
                self.selected
                    .saturating_sub(self.hits.tree.height.max(1) as usize),
            ),
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(row) = self.rows.get(self.selected).cloned() {
                    if row.entry.is_directory {
                        if self.expanded.insert(row.entry.path.clone()) {
                            self.load_directory(&row.entry.path);
                            self.rebuild_rows();
                        } else if self
                            .rows
                            .get(self.selected + 1)
                            .is_some_and(|next| next.depth > row.depth)
                        {
                            self.select(self.selected + 1);
                        }
                    } else {
                        self.open_preview(&row.entry.path);
                        self.focus = Focus::Preview;
                    }
                }
            }
            KeyCode::Left | KeyCode::Char('h') => self.collapse_or_parent(),
            _ => {}
        }
    }

    fn select(&mut self, index: usize) {
        self.selected = index.min(self.rows.len().saturating_sub(1));
        let height = self.hits.tree.height.max(1) as usize;
        if self.selected < self.tree_scroll {
            self.tree_scroll = self.selected;
        } else if self.selected >= self.tree_scroll + height {
            self.tree_scroll = self.selected + 1 - height;
        }
    }

    fn action_path(&self) -> Option<PathBuf> {
        if self.focus == Focus::Preview {
            self.editor
                .as_ref()
                .map(|editor| editor.path.clone())
                .or_else(|| self.preview_path.clone())
        } else {
            self.rows
                .get(self.selected)
                .map(|row| row.entry.path.clone())
        }
    }

    /*
    Purpose: Toggle a directory or load the selected file preview.
    Input: The selected tree row and the current pane width.
    Output: The new tree state or a text preview request.
    */
    fn activate_selected(&mut self) -> BrowserAction {
        let Some(row) = self.rows.get(self.selected).cloned() else {
            return BrowserAction::Changed;
        };
        if row.entry.is_directory {
            if !self.expanded.remove(&row.entry.path) {
                self.expanded.insert(row.entry.path.clone());
                self.load_directory(&row.entry.path);
            }
            self.rebuild_rows();
        } else if crate::prompt_images::is_video_path(&row.entry.path) {
            return BrowserAction::OpenDefault(row.entry.path);
        } else {
            self.open_preview(&row.entry.path);
            if self.hits.area.width < render::SPLIT_MIN_WIDTH {
                self.focus = Focus::Preview;
            }
        }
        BrowserAction::Changed
    }

    fn collapse_or_parent(&mut self) {
        let Some(row) = self.rows.get(self.selected).cloned() else {
            return;
        };
        if self.expanded.remove(&row.entry.path) {
            self.rebuild_rows();
        } else if let Some(parent) = row.entry.path.parent()
            && let Some(index) = self.rows.iter().position(|row| row.entry.path == parent)
        {
            self.select(index);
        }
    }

    fn open_preview(&mut self, path: &Path) {
        if self.editor.is_some() {
            self.notice = Some("Exit the current editor before you preview another file".into());
            return;
        }
        if self.preview_path.as_deref() == Some(path) {
            self.restore_line = self.reading_line().or(self.restore_line);
        } else {
            self.markdown = false;
            self.restore_line = None;
            self.horizontal = 0;
        }
        self.source = None;
        self.cancel_hover_click();
        self.row_hunks.clear();
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.preview_path = Some(path.to_path_buf());
        self.select_file_hunk();
        self.preview = None;
        self.preview_notice = None;
        self.preview_pending = self.send(Request::Preview {
            path: path.to_path_buf(),
            generation: self.preview_generation,
        });
    }

    fn load_directory(&mut self, path: &Path) {
        if self.directories.contains_key(path) || self.pending_directories.contains(path) {
            return;
        }
        self.request_directory(path);
    }

    fn request_directory(&mut self, path: &Path) {
        if self.send(Request::Directory {
            path: path.to_path_buf(),
            show_all: self.show_all,
            epoch: self.epoch,
        }) {
            self.pending_directories.insert(path.to_path_buf());
        }
    }

    fn send(&mut self, request: Request) -> bool {
        if self.requests.send(request).is_err() {
            self.notice = Some("The file browser worker stopped; close and reopen Files".into());
            false
        } else {
            true
        }
    }

    fn refresh(&mut self) {
        self.review.refresh_due();
        self.notice = None;
        self.refresh_tree();
        if let Some(path) = self.preview_path.clone() {
            self.open_preview(&path);
        }
    }

    fn refresh_tree(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.pending_directories.clear();
        self.directories
            .retain(|path, _| self.expanded.contains(path));
        for path in self.expanded.clone() {
            self.request_directory(&path);
        }
        self.rebuild_rows();
    }

    /*
    Purpose: Flatten the expanded directories and preserve the selected path.
    Input: The current directory cache and expansion set.
    Output: The visible rows and a valid selection index.
    */
    fn rebuild_rows(&mut self) {
        let selected_path = self
            .rows
            .get(self.selected)
            .map(|row| row.entry.path.clone());
        self.rows.clear();
        self.append_row(
            Entry {
                path: self.root.clone(),
                is_directory: true,
                is_symlink: false,
            },
            0,
        );
        self.selected = selected_path
            .and_then(|path| self.rows.iter().position(|row| row.entry.path == path))
            .unwrap_or(self.selected.min(self.rows.len().saturating_sub(1)));
        self.tree_scroll = self.tree_scroll.min(
            self.rows
                .len()
                .saturating_sub(self.hits.tree.height.max(1) as usize),
        );
    }

    /*
    Purpose: Append one entry and the cached children of expanded directories.
    Input: The entry and its depth in the tree.
    Output: Additional visible rows. Symlink entries have no children.
    */
    fn append_row(&mut self, entry: Entry, depth: usize) {
        let path = entry.path.clone();
        self.rows.push(TreeRow { entry, depth });
        if !self.expanded.contains(&path) {
            return;
        }
        let mut children = self.directories.get(&path).cloned().unwrap_or_default();
        if self.copilot() {
            for h in &self.review.hunks {
                let file = self.root.join(&h.path);
                let Some(name) = file
                    .strip_prefix(&path)
                    .ok()
                    .and_then(|p| p.components().next())
                else {
                    continue;
                };
                let child = path.join(name);
                if !children.iter().any(|e| e.path == child) {
                    children.push(Entry {
                        is_directory: child != file,
                        path: child,
                        is_symlink: false,
                    });
                }
            }
            children.sort_by(|a, b| {
                b.is_directory
                    .cmp(&a.is_directory)
                    .then(a.path.cmp(&b.path))
            });
        }
        for child in children {
            self.append_row(child, depth + 1);
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(all(test, unix))]
impl FileBrowserState {
    /// Purpose: Exercise mode changes with an actual embedded editor process.
    /// Input: A temporary file whose contents the child must leave unchanged.
    /// Output: A live PTY editor stand-in with an independent text buffer.
    pub(crate) fn start_mode_test_editor(&mut self, path: &Path) -> anyhow::Result<()> {
        let terminal = TerminalPane::spawn(
            "/bin/sh",
            &[std::ffi::OsStr::new("-c"), std::ffi::OsStr::new("cat")],
            &self.root,
            50,
            10,
        )?;
        self.editor = Some(EditorPane {
            terminal,
            path: path.to_path_buf(),
            editor: Editor::Nano,
        });
        self.focus = Focus::Preview;
        self.focused = true;
        self.visible = true;
        Ok(())
    }

    pub(crate) fn mode_test_editor_text(&mut self) -> String {
        let editor = self.editor.as_mut().expect("editor must remain owned");
        editor.terminal.poll();
        let area = Rect::new(0, 0, 50, 10);
        let mut buffer = Buffer::empty(area);
        editor.terminal.render(&mut buffer, area, true);
        buffer.content.iter().map(|cell| cell.symbol()).collect()
    }
}
