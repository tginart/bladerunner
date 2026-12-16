/*
Purpose: Keep one project list across all chats in a pager window.
Input: Local history, open agents and sidebar preferences.
Output: Selectable project and thread rows with live status.
*/

mod input;
mod render;
mod storage;

use super::actions::Effect;
use super::agent::AgentId;
use super::agent_view::AgentView;
use crate::views::dashboard::{RowState, classify_top_level};
use crate::views::file_browser::SideDivider;
use crate::views::session_title::entry_title;
use indexmap::IndexMap;
use ratatui::layout::Rect;
use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
pub use storage::{Edit, History, Preferences};
pub(super) use storage::{load, save};

const RECENT_PER_PROJECT: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Status {
    #[default]
    Idle,
    Working,
    Finished,
    NeedsInput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Thread {
    id: Option<String>,
    agent: Option<AgentId>,
    root: PathBuf,
    cwd: PathBuf,
    title: String,
    status: Status,
}

#[derive(Debug, Clone)]
enum Row {
    Heading(&'static str),
    Project(PathBuf, Status),
    Thread(Thread),
    More(PathBuf, usize),
    Hidden,
    Restore(PathBuf),
}

impl Row {
    fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Row::Thread(a), Row::Thread(b)) => match (&a.id, &b.id) {
                (Some(a), Some(b)) => a == b,
                _ => a.agent == b.agent,
            },
            (Row::Project(a, _), Row::Project(b, _))
            | (Row::Restore(a), Row::Restore(b))
            | (Row::More(a, _), Row::More(b, _)) => a == b,
            (Row::Hidden, Row::Hidden) => true,
            _ => false,
        }
    }
}

/*
Purpose: Retain navigation state while the active agent changes.
Input: The last history snapshot and current live threads.
Output: The rows and hit area of the last frame.
*/
#[derive(Default)]
pub(crate) struct Sidebar {
    open: bool,
    focused: bool,
    narrow: bool,
    busy: bool,
    error: Option<String>,
    area: Rect,
    divider: SideDivider,
    divider_pointer: Option<(u16, u16)>,
    history: History,
    live: Vec<Thread>,
    rows: Vec<Row>,
    collapsed: BTreeSet<PathBuf>,
    expanded: BTreeSet<PathBuf>,
    show_hidden: bool,
    offset: usize,
    selected: usize,
    active: Option<AgentId>,
}

impl Sidebar {
    pub(super) fn toggle(&mut self) {
        self.open = !self.open;
        self.focused = self.open;
        self.reset_area();
        self.active = None;
    }

    pub(super) fn needs_history(&self, agents: &IndexMap<AgentId, AgentView>) -> bool {
        self.open
            && !self.busy
            && self.error.is_none()
            && agents
                .values()
                .any(|a| !self.history.roots.contains_key(&a.session.cwd))
    }

    pub(super) fn request_history(&mut self, agents: &IndexMap<AgentId, AgentView>) -> Vec<Effect> {
        if !self.open || self.busy {
            return vec![];
        }
        self.busy = true;
        self.error = None;
        let folders = agents.values().map(|a| a.session.cwd.clone()).collect();
        vec![Effect::FetchProjects(folders)]
    }

    pub(super) fn save(&mut self, edit: Edit) -> Vec<Effect> {
        if self.busy {
            return vec![];
        }
        self.busy = true;
        self.error = None;
        vec![Effect::SaveProjectEdit(edit)]
    }

    pub(super) fn apply_history(&mut self, result: Result<History, String>) {
        self.busy = false;
        match result {
            Ok(history) => {
                self.history = history;
                self.active = None;
                self.rows.clear();
            }
            Err(error) => self.error = Some(error),
        }
    }

    pub(super) fn apply_edit(&mut self, result: Result<Preferences, String>) {
        self.busy = false;
        match result {
            Ok(prefs) => {
                self.history.prefs = prefs;
                self.rebuild();
                self.reveal_selection();
            }
            Err(error) => self.error = Some(error),
        }
    }

    /*
    Purpose: Use live state in preference to the saved copy of each thread.
    Input: The open agents in this window and the active agent ID.
    Output: A new list only when a visible property changes.
    */
    fn sync(&mut self, agents: &IndexMap<AgentId, AgentView>, active: AgentId) {
        let mut live: Vec<_> = agents.values().collect();
        live.sort_by_key(|a| std::cmp::Reverse(a.last_active_at));
        let threads = live
            .into_iter()
            .filter(|a| a.loading_placeholder_id.is_none() || a.session.loading_replay)
            .map(|a| {
                let cwd = &a.session.cwd;
                Thread {
                    id: a.session.session_id.as_ref().map(ToString::to_string),
                    agent: Some(a.session.id),
                    title: entry_title(a),
                    root: self.history.roots.get(cwd).unwrap_or(cwd).clone(),
                    cwd: cwd.clone(),
                    status: status(a),
                }
            })
            .collect::<Vec<_>>();
        let changed = self.active != Some(active);
        self.active = Some(active);
        if self.live != threads || self.rows.is_empty() {
            self.live = threads;
            self.rebuild();
        }
        if changed {
            if let Some(idx) = self
                .rows
                .iter()
                .position(|row| matches!(row, Row::Thread(t) if t.agent == Some(active)))
            {
                self.selected = idx;
            }
            self.reveal_selection();
        }
    }

    /*
    Purpose: Show each thread once. Keep pinned threads outside project filters.
    Input: The cached live and historical sessions, newest first.
    Output: Global pins, projects and a control to restore hidden projects.
    */
    fn rebuild(&mut self) {
        let prefs = &self.history.prefs;
        let mut seen = HashSet::new();
        let mut pins = Vec::new();
        let mut groups: IndexMap<&PathBuf, Vec<&Thread>> = IndexMap::new();
        for t in self.live.iter().chain(&self.history.threads) {
            if let Some(id) = &t.id
                && !seen.insert(id)
            {
                continue;
            }
            if t.id.as_ref().is_some_and(|id| prefs.threads.contains(id)) {
                pins.push(Row::Thread(t.clone()));
            } else if !prefs.hidden.contains(&t.root) {
                groups.entry(&t.root).or_default().push(t);
            }
        }
        for root in &prefs.projects {
            if !prefs.hidden.contains(root) {
                groups.entry(root).or_default();
            }
        }
        let mut rows = Vec::new();
        if !pins.is_empty() {
            rows.push(Row::Heading("Pinned"));
            rows.extend(pins);
        }
        rows.push(Row::Heading("Projects"));
        groups.sort_by_cached_key(|root, _| !prefs.projects.contains(*root));
        for (root, threads) in groups {
            let badge = threads.iter().map(|t| t.status).max().unwrap_or_default();
            rows.push(Row::Project(root.clone(), badge));
            if self.collapsed.contains(root) {
                continue;
            }
            let live_count = threads.iter().take_while(|t| t.agent.is_some()).count();
            let limit = if self.expanded.contains(root) {
                threads.len()
            } else {
                RECENT_PER_PROJECT.max(live_count)
            };
            for thread in threads.iter().take(limit) {
                rows.push(Row::Thread((*thread).clone()));
            }
            if threads.len() > limit {
                rows.push(Row::More(root.clone(), threads.len() - limit));
            }
        }
        if !prefs.hidden.is_empty() {
            rows.push(Row::Hidden);
            if self.show_hidden {
                rows.extend(prefs.hidden.iter().cloned().map(Row::Restore));
            }
        }
        // Live updates and pin edits can move a row under the keyboard cursor.
        let previous = self.rows.get(self.selected);
        if let Some(previous) = previous
            && let Some(next) = rows.iter().position(|row| previous.same_target(row))
        {
            self.selected = next;
        }
        self.rows = rows;
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.offset = self.offset.min(self.max_offset());
    }
}

fn status(agent: &AgentView) -> Status {
    if !agent.no_input_overlay_pending() {
        return Status::NeedsInput;
    }
    match classify_top_level(agent) {
        RowState::NeedsInput => Status::NeedsInput,
        RowState::Working => Status::Working,
        _ if agent.unread_completion => Status::Finished,
        _ => Status::Idle,
    }
}

#[cfg(test)]
mod tests;
