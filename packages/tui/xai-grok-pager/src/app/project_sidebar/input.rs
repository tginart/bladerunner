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

#[derive(Clone, Copy)]
enum Intent {
    Open,
    Pin,
    Hide,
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
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                if k.code == KeyCode::F(6) && k.modifiers.is_empty() {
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
                    return self.narrow.then_some(InputOutcome::Unchanged);
                }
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

    /*
    Purpose: Give the divider its full drag before the sidebar checks row actions.
    Input: The mouse position in screen cells.
    Output: The action for the visible row or header button.
    */
    fn mouse(&mut self, mouse: &MouseEvent) -> Option<InputOutcome> {
        let pos = (mouse.column, mouse.row);
        if self
            .divider
            .handle_mouse(BrowserLayout::Left, mouse.kind, pos.into())
        {
            self.divider_pointer = Some(pos);
            return Some(InputOutcome::Changed);
        }
        if self.divider_pointer.take().is_some() && mouse.kind == MouseEventKind::Moved {
            return Some(InputOutcome::Changed);
        }
        let down = mouse.kind == MouseEventKind::Down(MouseButton::Left);
        if !self.area.contains(pos.into()) {
            if down {
                self.focused = false;
            }
            return self.narrow.then_some(InputOutcome::Unchanged);
        }
        match mouse.kind {
            MouseEventKind::ScrollDown => self.offset = (self.offset + 3).min(self.max_offset()),
            MouseEventKind::ScrollUp => self.offset = self.offset.saturating_sub(3),
            MouseEventKind::Down(MouseButton::Left) => {
                let y = usize::from(mouse.row - self.area.y);
                let right = self.area.right() - mouse.column;
                if y == 0 && right <= 4 {
                    self.toggle();
                } else if y > 0 && y <= self.height() {
                    let idx = self.offset + y - 1;
                    if idx < self.rows.len() {
                        self.selected = idx;
                        self.focused = true;
                        let intent = if right <= 4 {
                            Intent::Pin
                        } else if right <= 7 && matches!(self.rows[idx], Row::Project(..)) {
                            Intent::Hide
                        } else {
                            Intent::Open
                        };
                        return Some(self.activate(intent));
                    }
                } else {
                    self.focused = true;
                }
            }
            MouseEventKind::Up(_) | MouseEventKind::Drag(_) => return None,
            _ => return Some(InputOutcome::Unchanged),
        }
        Some(InputOutcome::Changed)
    }

    /*
    Purpose: Use the exact thread or project that the last frame displayed.
    Input: The requested operation and current row.
    Output: A navigation action, a preference edit or a local redraw.
    */
    fn activate(&mut self, intent: Intent) -> InputOutcome {
        let Some(row) = self.rows.get(self.selected).cloned() else {
            return InputOutcome::Unchanged;
        };
        let edit = match (row, intent) {
            (Row::Project(root, _), Intent::Pin) => Edit::Project(root),
            (Row::Project(root, _), Intent::Hide) | (Row::Restore(root), _) => {
                Edit::Visibility(root)
            }
            (Row::Thread(t), Intent::Pin) => {
                let Some(id) = t.id else {
                    return InputOutcome::Unchanged;
                };
                Edit::Thread(id)
            }
            (Row::Thread(t), Intent::Open) => {
                let action = if let Some(agent) = t.agent {
                    Action::FocusProjectThread(agent)
                } else if let Some(id) = t.id {
                    Action::LoadSession(id, Some(t.cwd), false)
                } else {
                    return InputOutcome::Unchanged;
                };
                if self.narrow {
                    self.toggle();
                }
                self.focused = false;
                return InputOutcome::Action(action);
            }
            (row, Intent::Open) => {
                match row {
                    Row::Project(root, _) => toggle(&mut self.collapsed, root),
                    Row::More(root, _) => {
                        self.expanded.insert(root);
                    }
                    Row::Hidden => self.show_hidden = !self.show_hidden,
                    _ => return InputOutcome::Unchanged,
                }
                self.rebuild();
                return InputOutcome::Changed;
            }
            _ => return InputOutcome::Unchanged,
        };
        InputOutcome::Action(Action::EditProjectList(edit))
    }

    fn move_by(&mut self, delta: isize) -> InputOutcome {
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
