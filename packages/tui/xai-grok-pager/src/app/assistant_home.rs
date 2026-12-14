//! Purpose: Keep Home actions bound to the assistants the user sees.
//! Input: The local roster, status and briefing files.
//! Output: A single snapshot for both layout and input. No model request.

use std::time::{Duration, Instant};

use xai_grok_shell::assistant::{self, Assistant};

use super::actions::Action;
use super::app_view::InputOutcome;

const REFRESH: Duration = Duration::from_secs(3);
const PAGE_SIZE: usize = 5;

#[derive(Default)]
pub(crate) struct AssistantHome {
    pub(super) rows: Vec<AssistantRow>,
    pub(super) chief: Option<Briefing>,
    updated: Option<Instant>,
    pub(super) page: Option<usize>,
    pub(super) choosing: bool,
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
        if self.updated.is_some_and(|t| t.elapsed() < REFRESH) {
            return;
        }
        self.updated = Some(Instant::now());
        let all = match assistant::list() {
            Ok(all) => all,
            Err(e) => {
                tracing::warn!(error=%e, "Cannot read assistant roster");
                return;
            }
        };
        let chief = all.iter().find(|a| a.active && a.chief);
        if has_draft
            && let Some(old) = &mut self.chief
            && chief.map(|a| &a.name) != Some(&old.name)
        {
            old.status = "Chief changed".into();
            old.lines = vec!["Clear your draft to refresh the recipient.".into()];
            return;
        }
        self.rows.clear();
        self.chief = None;
        if let Some(chief) = chief {
            self.fill(chief, &all);
        }
    }

    /// Purpose: Show the Chief first and keep ordinary session actions available.
    /// Input: The current Chief and roster. Output: The briefing and visible actions.
    fn fill(&mut self, chief: &Assistant, roster: &[Assistant]) {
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
        let team = if self.page.is_some() {
            "Hide assistants"
        } else {
            "View assistants"
        };
        push("team", "ctrl+a", team.into(), name);
        if let Some(page) = self.page {
            let candidates: Vec<_> = roster
                .iter()
                .filter(|a| a.active && !(self.choosing && a.chief))
                .collect();
            let pages = candidates.len().div_ceil(PAGE_SIZE).max(1);
            let page = page % pages;
            self.page = Some(page);
            for a in candidates.iter().skip(page * PAGE_SIZE).take(PAGE_SIZE) {
                if self.choosing {
                    push(
                        "chief",
                        "select",
                        format!("  Make {} Chief of Staff", a.name),
                        &a.name,
                    );
                } else {
                    push(
                        "assistants",
                        "open",
                        format!("  {} · {}", a.name, a.status()),
                        &a.name,
                    );
                }
            }
            if pages > 1 {
                push(
                    "more",
                    "",
                    format!("Next page · {} of {pages}", page + 1),
                    name,
                );
            }
            if self.choosing || candidates.len() > 1 {
                let label = if self.choosing {
                    "Cancel transfer"
                } else {
                    "Change Chief of Staff"
                };
                push("choose", "", label.into(), name);
            }
        }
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
