/*
Purpose: Route sidebar input without changes to the active chat draft.
Input: Keyboard and mouse events for the last frame.
Output: A local selection change or a pager action.
*/

use super::{Edit, Row, Sidebar, storage::toggle};
use crate::app::actions::Action;
use crate::app::app_view::InputOutcome;
use crate::views::file_browser::BrowserLayout;
use crossterm::event::{
    Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;

// Each button occupies three cells. The last column belongs to the divider.
pub(super) const PIN: u16 = 3;
pub(super) const HIDE: u16 = 6;
pub(super) const NEW: u16 = 9;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Intent {
    Open,
    New,
    Collapse,
    Pin,
    Hide,
    Page(isize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    Close,
    Refresh,
    Focus,
    Resize,
    Row(usize, Intent),
}

impl Sidebar {
    /*
    Purpose: Take keyboard input only while the sidebar has focus.
    Input: One normalized terminal event.
    Output: None if the chat must receive the event.
    */
    pub(in crate::app) fn input(&mut self, event: &Event) -> Option<InputOutcome> {
        if !self.open || self.area.is_empty() {
            return None;
        }
        match event {
            Event::Mouse(mouse) => self.mouse(mouse),
            Event::FocusLost if self.pointer.take().is_some() => Some(InputOutcome::Changed),
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                if k.code == KeyCode::F(6) && k.modifiers.is_empty() {
                    self.pointer = None;
                    if self.narrow {
                        self.toggle();
                    } else {
                        self.focused = !self.focused;
                        self.reveal_selection();
                    }
                    return Some(InputOutcome::Changed);
                }
                if !self.focused {
                    return None;
                }
                if k.modifiers.contains(KeyModifiers::CONTROL) {
                    return Some(InputOutcome::Unchanged);
                }
                self.pointer = None;
                let result = match k.code {
                    KeyCode::Esc | KeyCode::Tab if !self.narrow => {
                        self.focused = false;
                        InputOutcome::Changed
                    }
                    KeyCode::Char('q') | KeyCode::Esc => {
                        self.toggle();
                        InputOutcome::Changed
                    }
                    KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
                    KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
                    KeyCode::PageDown => self.move_by(self.height() as isize),
                    KeyCode::PageUp => self.move_by(-(self.height() as isize)),
                    KeyCode::Enter => self.activate(Intent::Open),
                    KeyCode::Char('n' | '+') => self.activate(Intent::New),
                    KeyCode::Char('c') => self.activate(Intent::Collapse),
                    KeyCode::Char('p') => self.activate(Intent::Pin),
                    KeyCode::Char('h') => self.activate(Intent::Hide),
                    KeyCode::Char('r') => InputOutcome::Action(Action::RefreshProjects),
                    _ => InputOutcome::Unchanged,
                };
                Some(result)
            }
            Event::Paste(_) if self.focused => Some(InputOutcome::Unchanged),
            _ => None,
        }
    }

    pub(super) fn button_rect(&self, column: u16, y: u16) -> Rect {
        Rect::new(self.area.right() - column - 1, y, 3, 1)
    }

    /*
    Purpose: Use one hit test for button color, help text and clicks.
    Input: The last pointer position and the rows on the screen.
    Output: The actionable control under the pointer, if any.
    */
    pub(super) fn target(&self) -> Option<Target> {
        let (x, y) = self.pointer?;
        if !self.area.contains((x, y).into()) {
            return None;
        }
        if x == self.area.right() - 1 && !self.narrow {
            return Some(Target::Resize);
        }
        let hit = |column| self.button_rect(column, y).contains((x, y).into());
        let line = usize::from(y - self.area.y);
        if line == 0 {
            return if hit(PIN) {
                Some(Target::Close)
            } else if hit(HIDE) {
                Some(Target::Refresh)
            } else {
                None
            };
        }
        if y == self.area.bottom() - 2 {
            return self
                .footer_buttons()
                .into_iter()
                .find_map(|(rect, target, _)| rect.contains((x, y).into()).then_some(target));
        }
        if line > self.height() {
            return None;
        }
        let index = self.offset + line - 1;
        let row = self.rows.get(index)?;
        let editable = match row {
            Row::Heading(_) => return None,
            Row::Project(..) => true,
            Row::Thread(t) => t.id.is_some(),
            _ => false,
        };
        let intent = if editable && hit(PIN) {
            Intent::Pin
        } else if editable && hit(HIDE) {
            Intent::Hide
        } else if matches!(row, Row::Project(..)) && hit(NEW) {
            Intent::New
        } else if let Some((_, delta)) = self
            .page_arrows(index)
            .into_iter()
            .flatten()
            .find(|(col, _)| *col == x)
        {
            Intent::Page(delta)
        } else {
            Intent::Open
        };
        Some(Target::Row(index, intent))
    }

    /*
    Purpose: Keep both page arrows available when only one thread fits.
    Input: A sidebar row index.
    Output: The column and signed step for each available arrow.
    */
    pub(super) fn page_arrows(&self, index: usize) -> [Option<(u16, isize)>; 2] {
        let mut arrows = [None, None];
        if let Row::Thread(t) = &self.rows[index]
            && let Some(window) = self.windows.get(&t.root)
            && window.rows.contains(&index)
        {
            let page = window.rows.len() as isize;
            let x = self.area.x + 1;
            if index == window.rows.start && window.offset > 0 {
                arrows[0] = Some((x, -page));
            }
            if index + 1 == window.rows.end && window.offset < window.max_offset() {
                arrows[1] = Some((x + u16::from(page == 1), page));
            }
        }
        arrows
    }

    /*
    Purpose: Let the divider finish a drag before the sidebar checks row actions.
    Input: The mouse position in screen cells.
    Output: A redraw when the target changes or an action for the clicked control.
    */
    fn mouse(&mut self, mouse: &MouseEvent) -> Option<InputOutcome> {
        let pos = (mouse.column, mouse.row);
        let previous = self.target();
        let inside = self.area.contains(pos.into());
        self.pointer = inside.then_some(pos);
        if self
            .divider
            .handle_mouse(BrowserLayout::Left, mouse.kind, pos.into())
        {
            return Some(InputOutcome::Changed);
        }
        if !inside {
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                self.focused = false;
            }
            if previous.is_some() && mouse.kind == MouseEventKind::Moved {
                return Some(InputOutcome::Changed);
            }
            return self.narrow.then_some(InputOutcome::Unchanged);
        }
        let target = self.target();
        let result = match mouse.kind {
            MouseEventKind::Moved if target != previous => InputOutcome::Changed,
            MouseEventKind::ScrollDown => self.scroll(target, 3),
            MouseEventKind::ScrollUp => self.scroll(target, -3),
            MouseEventKind::Down(MouseButton::Left) => match target {
                Some(Target::Close) => {
                    self.toggle();
                    InputOutcome::Changed
                }
                Some(Target::Refresh) => InputOutcome::Action(Action::RefreshProjects),
                Some(Target::Focus) => {
                    self.focused = true;
                    self.reveal_selection();
                    InputOutcome::Changed
                }
                Some(Target::Row(index, intent)) => {
                    self.selected = index;
                    self.focused = true;
                    self.activate(intent)
                }
                _ => {
                    self.focused = true;
                    InputOutcome::Changed
                }
            },
            MouseEventKind::Up(_) | MouseEventKind::Drag(_) => return None,
            _ => InputOutcome::Unchanged,
        };
        Some(result)
    }

    /*
    Purpose: Scroll the project under the pointer until it reaches an edge.
    Input: The pointer target and signed number of rows.
    Output: Only the project moves, or the outer list moves at the edge.
    */
    fn scroll(&mut self, target: Option<Target>, delta: isize) -> InputOutcome {
        if let Some(Target::Row(index, _)) = target
            && let Some(Row::Thread(t)) = self.rows.get(index)
            && let Some(window) = self.windows.get_mut(&t.root)
            && window.rows.contains(&index)
        {
            // A wheel tick must not skip threads on a short page.
            let page = window.rows.len() as isize;
            let offset = window
                .offset
                .saturating_add_signed(delta.clamp(-page, page))
                .min(window.max_offset());
            if window.offset != offset {
                window.offset = offset;
                let root = t.root.clone();
                self.fill_window(&root);
                return InputOutcome::Changed;
            }
        }
        self.offset = self
            .offset
            .saturating_add_signed(delta)
            .min(self.max_offset());
        // A shortcut after a wheel event must act on a visible row.
        if self.focused && !self.rows.is_empty() {
            let bottom = (self.offset + self.height()).min(self.rows.len()) - 1;
            self.selected = self.selected.clamp(self.offset, bottom);
            if matches!(self.rows[self.selected], Row::Heading(_)) {
                self.move_by(if self.selected == bottom { -1 } else { 1 });
            }
        }
        InputOutcome::Changed
    }

    fn toggle_project(&mut self) -> InputOutcome {
        let Some(root) = self.selected_root() else {
            return InputOutcome::Unchanged;
        };
        let Some(index) = self
            .rows
            .iter()
            .position(|row| matches!(row, Row::Project(path, _) if path == &root))
        else {
            return InputOutcome::Unchanged;
        };
        self.selected = index;
        toggle(&mut self.collapsed, root);
        self.rebuild();
        self.reveal_selection();
        InputOutcome::Changed
    }

    pub(in crate::app) fn pin_selected(&mut self) -> InputOutcome {
        self.activate(Intent::Pin)
    }

    /*
    Purpose: Use the exact thread or project that the last frame displayed.
    Input: The requested operation and current row.
    Output: A navigation action, a preference edit or a local redraw.
    */
    fn activate(&mut self, intent: Intent) -> InputOutcome {
        if intent == Intent::Collapse {
            return self.toggle_project();
        }
        if intent == Intent::New {
            return match self.selected_root() {
                Some(root) => InputOutcome::Action(Action::NewProjectChat(root)),
                None => InputOutcome::Unchanged,
            };
        }
        let Some(row) = self.rows.get(self.selected).cloned() else {
            return InputOutcome::Unchanged;
        };
        let edit = match (row, intent) {
            (Row::Project(..), Intent::Open) => return self.toggle_project(),
            (Row::Project(root, _), Intent::Pin) => Edit::Project(root),
            (Row::Project(root, _), Intent::Hide)
            | (Row::Restore(root), Intent::Open | Intent::Hide) => Edit::Visibility(root),
            (Row::Thread(t), Intent::Pin) => {
                let Some(id) = t.id else {
                    return InputOutcome::Unchanged;
                };
                Edit::Thread(id)
            }
            (Row::Thread(t), Intent::Hide)
            | (Row::RestoreThread(t), Intent::Open | Intent::Hide) => {
                let Some(id) = t.id else {
                    return InputOutcome::Unchanged;
                };
                Edit::ThreadVisibility(id)
            }
            (Row::Thread(t), Intent::Open) => {
                let action = if let Some(agent) = t.agent {
                    Action::FocusProjectThread(agent)
                } else if let Some(id) = t.id {
                    Action::LoadSession(id, Some(t.cwd), false)
                } else {
                    return InputOutcome::Unchanged;
                };
                self.focus_chat();
                return InputOutcome::Action(action);
            }
            (Row::Thread(_), Intent::Page(delta)) => return self.scroll(self.target(), delta),
            (Row::Hidden(_), Intent::Open) => {
                self.show_hidden = !self.show_hidden;
                self.rebuild();
                self.reveal_selection();
                return InputOutcome::Changed;
            }
            _ => return InputOutcome::Unchanged,
        };
        InputOutcome::Action(Action::EditProjectList(edit))
    }

    /*
    Purpose: Let arrow and page keys reach every thread in a project.
    Input: A signed row or page step.
    Output: The cursor moves inside its project, then to adjacent sidebar rows.
    */
    pub(super) fn move_by(&mut self, delta: isize) -> InputOutcome {
        if let Some(Row::Thread(t)) = self.rows.get(self.selected)
            && let Some(window) = self.windows.get_mut(&t.root)
            && window.rows.contains(&self.selected)
        {
            let current = window.offset + self.selected - window.rows.start;
            let page = window.rows.len() as isize;
            let next = current
                .saturating_add_signed(delta.clamp(-page, page))
                .min(window.indices.len() - 1);
            if current != next {
                window.reveal(next);
                self.selected = window.rows.start + next - window.offset;
                let root = t.root.clone();
                self.fill_window(&root);
                self.reveal_selection();
                return InputOutcome::Changed;
            }
        }
        let mut index = self
            .selected
            .saturating_add_signed(delta)
            .min(self.rows.len().saturating_sub(1));
        while let Some(row) = self.rows.get(index) {
            if !matches!(row, Row::Heading(_)) {
                self.selected = index;
                break;
            }
            let step = if index == 0 { 1 } else { delta.signum() };
            let Some(next) = index.checked_add_signed(step) else {
                break;
            };
            index = next;
        }
        self.reveal_selection();
        InputOutcome::Changed
    }

    pub(super) fn height(&self) -> usize {
        usize::from(self.area.height.saturating_sub(3))
    }

    pub(super) fn max_offset(&self) -> usize {
        self.rows.len().saturating_sub(self.height())
    }

    pub(super) fn reveal_selection(&mut self) {
        self.offset = self
            .offset
            .min(self.selected)
            .max((self.selected + 1).saturating_sub(self.height()))
            .min(self.max_offset());
    }
}
