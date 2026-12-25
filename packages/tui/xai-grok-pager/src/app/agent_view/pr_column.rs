//! Purpose: Connect the PR viewer to the main session and its composer.
//! Input: The session's snapshot and terminal events. Output: View and focus changes.

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};

use super::{AgentPane, AgentView};
use crate::app::app_view::InputOutcome;
use crate::views::pull_request::Outcome;

impl AgentView {
    pub(crate) fn pr_column_is_open(&self) -> bool {
        self.pull_request.as_ref().is_some_and(|pr| pr.in_column())
    }

    pub(super) fn pr_column_can_draw(&self) -> bool {
        self.pr_column_is_open() && self.browser_area_available()
    }

    pub(crate) fn pr_column_focused(&self) -> bool {
        self.pr_column_can_draw()
            && self
                .pull_request
                .as_ref()
                .is_some_and(|pr| pr.column_focused)
    }

    /// Purpose: Keep the main chat usable while the PR occupies the other pane.
    /// Input: A key, paste, or pointer event. Output: The result when the PR owns it.
    pub(super) fn handle_pr_column_input(&mut self, event: &Event) -> Option<InputOutcome> {
        if !self.pr_column_can_draw() {
            return None;
        }
        let focus_viewer = self.tab_focuses_workspace(event);
        let viewer = self.pull_request.as_mut()?;
        let outcome = match event {
            Event::Key(key) if key.kind == KeyEventKind::Release => return None,
            Event::Key(key)
                if key.code == KeyCode::Char('q') && key.modifiers == KeyModifiers::CONTROL =>
            {
                return None;
            }
            Event::Key(key) if viewer.column_focused => viewer.key(key),
            Event::Key(_) if focus_viewer => {
                viewer.focus_first_pane();
                return Some(InputOutcome::Changed);
            }
            Event::Mouse(mouse) => {
                let pos = (mouse.column, mouse.row);
                if viewer
                    .divider
                    .handle_mouse(viewer.layout, mouse.kind, pos.into())
                {
                    viewer.clear_pointer();
                    return Some(InputOutcome::Changed);
                }
                let inside = viewer.contains(pos);
                if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                    viewer.column_focused = inside;
                }
                if !inside {
                    let changed = viewer.clear_pointer();
                    if changed && mouse.kind == MouseEventKind::Moved {
                        return Some(InputOutcome::Changed);
                    }
                    return None;
                }
                viewer.mouse(mouse)
            }
            Event::Paste(_) if viewer.column_focused => return Some(InputOutcome::Changed),
            _ => return None,
        };
        match outcome {
            Outcome::Control(control) => Some(InputOutcome::Action(
                crate::app::actions::Action::PullRequestControl(control),
            )),
            Outcome::FocusPrompt | Outcome::AskMain => {
                let excerpt = if matches!(outcome, Outcome::AskMain) {
                    viewer.main_chat_excerpt()
                } else {
                    None
                };
                if self.set_active_pane(AgentPane::Prompt, false) {
                    self.pull_request.as_mut()?.column_focused = false;
                    if let Some(text) = excerpt {
                        self.prompt.textarea.clear_selection();
                        if !self.prompt.text().is_empty() {
                            self.prompt.append_text("\n");
                        }
                        self.prompt.handle_paste(&text);
                    }
                }
                Some(InputOutcome::Changed)
            }
            Outcome::Changed => Some(InputOutcome::Changed),
        }
    }
}
