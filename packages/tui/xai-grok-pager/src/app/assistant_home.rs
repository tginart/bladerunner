//! Purpose: Keep Home actions bound to the assistants the user sees.
//! Input: The local roster, status and briefing files.
//! Output: A single snapshot for both layout and input. No model request.

use std::time::{Duration, Instant};

use xai_grok_shell::assistant::{self, Assistant};

use super::actions::Action;
use super::app_view::InputOutcome;

const REFRESH: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(crate) struct AssistantHome {
    pub(super) rows: Vec<AssistantRow>,
    pub(super) chief: Option<Briefing>,
    updated: Option<Instant>,
    refresh_after_clear: bool,
    pub(super) pending: Option<super::dispatch::assistant::Handoff>,
    pub(super) error: Option<String>,
}

pub(crate) struct Briefing {
    pub name: String,
    pub status: String,
    pub lines: Vec<String>,
}

pub(crate) struct AssistantRow {
    pub label: String,
    pub key: &'static str,
    pub(crate) command: &'static str,
    pub(crate) name: String,
}

impl AssistantRow {
    pub(super) fn action(&self) -> InputOutcome {
        let action = match self.command {
            "new" => Action::NewSession,
            command => Action::Assistant(command, self.name.clone()),
        };
        InputOutcome::Action(action)
    }
}

impl AssistantHome {
    pub(super) fn invalidate(&mut self) {
        self.updated = None;
    }

    /// Purpose: Refresh local status without changing the recipient of a draft.
    /// Input: The draft state and the local registry. Output: Updated menu rows.
    pub(super) fn refresh(&mut self, has_draft: bool) {
        self.refresh_with(has_draft, assistant::list);
    }

    /// Purpose: Keep both the prompt label and Enter action on the same recipient.
    /// Input: The draft state and a source for the local roster.
    /// Output: The Home snapshot. A clear draft permits an immediate recipient change.
    fn refresh_with(
        &mut self,
        has_draft: bool,
        list: impl FnOnce() -> anyhow::Result<Vec<Assistant>>,
    ) {
        if self.refresh_after_clear && !has_draft {
            self.refresh_after_clear = false;
        } else if self.updated.is_some_and(|t| t.elapsed() < REFRESH) {
            return;
        }
        self.updated = Some(Instant::now());
        let all = match list() {
            Ok(all) => all,
            Err(e) => {
                tracing::warn!(error=%e, "Cannot read assistant roster");
                return;
            }
        };
        let chief = all.iter().find(|a| a.active && a.chief);
        let current = self.chief.as_ref().map(|old| &old.name);
        self.refresh_after_clear = has_draft && current != chief.map(|a| &a.name);
        if self.refresh_after_clear {
            if let Some(old) = &mut self.chief {
                old.status = "Chief changed".into();
                old.lines = vec!["Clear your draft to refresh the recipient.".into()];
            }
            return;
        }
        self.rows.clear();
        self.chief = None;
        if let Some(chief) = chief {
            self.fill(chief);
        }
    }

    /// Purpose: Show the Chief first and keep ordinary session actions available.
    /// Input: The current Chief. Output: The briefing and visible actions.
    fn fill(&mut self, chief: &Assistant) {
        let name = &chief.name;
        let status = chief.status();
        let needs_help = status != "Online" && status != "Working" && status != "Connecting";
        let retry = status == "Offline"
            || status.starts_with("Unavailable")
            || status.starts_with("Missing");
        let lines = if let Some(error) = &self.error {
            vec![error.clone()]
        } else if needs_help && status != "Offline" {
            vec![status.clone()]
        } else {
            read_briefing(chief)
        };
        self.chief = Some(Briefing {
            name: name.clone(),
            status: if status.starts_with("Missing folder") {
                "Missing folder".into()
            } else if status.starts_with("Open ") {
                "Review trust".into()
            } else {
                status.split(" · ").next().unwrap_or(&status).to_owned()
            },
            lines,
        });
        let mut push = |command, key, label: String, target: &str| {
            self.rows.push(AssistantRow {
                label,
                key,
                command,
                name: target.to_owned(),
            });
        };
        push("assistants", "ctrl+g", format!("Talk to {name}"), name);
        if retry || self.error.is_some() {
            push("retry", "", "Retry connection".into(), name);
        }
        push("team", "ctrl+a", "Assistants".into(), name);
        push("new", "ctrl+n", "New session".into(), name);
    }
}

fn read_briefing(chief: &Assistant) -> Vec<String> {
    let path = chief.dir().join("BRIEFING.md");
    match std::fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
            .take(3)
            .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => vec![format!("Could not read the briefing · {e}")],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::app_view::{AuthState, tests::test_app};
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    fn chief(name: &str) -> Assistant {
        Assistant {
            name: name.into(),
            id: name.into(),
            original: "/missing".into(),
            cwd: "/missing".into(),
            active: true,
            chief: true,
            yolo: false,
            auto: false,
            generation: 1,
            previous_mode: None,
        }
    }

    /// Purpose: Check Enter and the Home snapshot if a draft predates the first Chief.
    /// Input: A new-chat draft and a new Chief in the local roster.
    /// Output: The draft stays in a new chat until the user clears it.
    #[test]
    fn home_draft_stays_in_a_new_chat_when_the_first_chief_appears() {
        let mut app = test_app();
        app.auth_state = AuthState::Done;
        app.welcome_prompt_focused = true;
        app.assistant_home.refresh_with(false, || Ok(vec![]));
        app.welcome_prompt.set_text("new chat");
        app.assistant_home.invalidate();
        app.assistant_home
            .refresh_with(true, || Ok(vec![chief("Ada")]));
        assert!(app.assistant_home.chief.is_none());
        assert!(app.assistant_home.rows.is_empty());
        let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            app.handle_input(&enter),
            InputOutcome::Action(Action::NewSession)
        ));

        app.welcome_prompt.set_text("");
        app.assistant_home
            .refresh_with(false, || Ok(vec![chief("Ada")]));
        assert_eq!(app.assistant_home.chief.as_ref().unwrap().name, "Ada");
        assert_eq!(app.assistant_home.rows[0].name, "Ada");
    }

    /// Purpose: Verify that the prompt label and Enter still refer to the original Chief.
    /// Input: A draft for Ada and a roster that replaces Ada with Jules.
    /// Output: Home selects Jules only after the user clears the draft.
    #[test]
    fn home_draft_keeps_the_original_chief_until_clear() {
        let mut app = test_app();
        app.auth_state = AuthState::Done;
        app.welcome_prompt_focused = true;
        app.assistant_home
            .refresh_with(false, || Ok(vec![chief("Ada")]));
        app.welcome_prompt.set_text("for Ada");
        app.assistant_home.invalidate();
        app.assistant_home
            .refresh_with(true, || Ok(vec![chief("Jules")]));
        let previous = app.assistant_home.chief.as_ref().unwrap();
        assert_eq!(previous.name, "Ada");
        assert_eq!(previous.status, "Chief changed");
        let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            app.handle_input(&enter),
            InputOutcome::Action(Action::Assistant("send-chief", name)) if name == "Ada"
        ));

        app.welcome_prompt.set_text("");
        app.assistant_home
            .refresh_with(false, || Ok(vec![chief("Jules")]));
        assert_eq!(app.assistant_home.chief.as_ref().unwrap().name, "Jules");
        assert_eq!(app.assistant_home.rows[0].name, "Jules");
    }
}
