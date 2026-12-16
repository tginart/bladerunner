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
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::path::{Path, PathBuf};
pub use storage::{Edit, History, Preferences};
pub(super) use storage::{load, save};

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

impl Thread {
    fn same_session(&self, other: &Self) -> bool {
        match (&self.id, &other.id) {
            (Some(a), Some(b)) => a == b,
            _ => self.agent.is_some() && self.agent == other.agent,
        }
    }
}

#[derive(Debug, Clone)]
enum Row {
    Heading(&'static str),
    Project(PathBuf, Status),
    Thread(Thread),
    Hidden(usize),
    Restore(PathBuf),
    RestoreThread(Thread),
}

impl Row {
    fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Row::Thread(a), Row::Thread(b)) | (Row::RestoreThread(a), Row::RestoreThread(b)) => {
                a.same_session(b)
            }
            (Row::Project(a, _), Row::Project(b, _)) | (Row::Restore(a), Row::Restore(b)) => a == b,
            (Row::Hidden(_), Row::Hidden(_)) => true,
            _ => false,
        }
    }
}

/*
Purpose: Keep each project's scroll position separate from the sidebar.
Input: Indices into the live and saved threads, in that order.
Output: A fixed range of rows for the visible part of this project.
*/
struct ThreadWindow {
    indices: Vec<usize>,
    offset: usize,
    rows: std::ops::Range<usize>,
}

impl ThreadWindow {
    fn max_offset(&self) -> usize {
        self.indices.len() - self.rows.len()
    }

    fn reveal(&mut self, index: usize) {
        self.offset = self
            .offset
            .min(index)
            .max((index + 1).saturating_sub(self.rows.len()));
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
    pending_edits: VecDeque<Edit>,
    error: Option<String>,
    area: Rect,
    page_size: u16,
    divider: SideDivider,
    pointer: Option<(u16, u16)>,
    history: History,
    live: Vec<Thread>,
    rows: Vec<Row>,
    collapsed: BTreeSet<PathBuf>,
    windows: BTreeMap<PathBuf, ThreadWindow>,
    show_hidden: bool,
    offset: usize,
    selected: usize,
    active: Option<AgentId>,
}

impl Sidebar {
    pub(super) fn enter_project(&mut self, root: &Path) {
        self.error = None;
        self.collapsed.remove(root);
        self.focus_chat();
    }

    pub(super) fn focus_chat(&mut self) {
        if self.narrow && self.open {
            self.toggle();
        }
        self.focused = false;
    }

    pub(super) fn creation_error(&mut self, message: &str) {
        self.error = Some(message.to_owned());
    }

    pub(super) fn selected_root(&self) -> Option<PathBuf> {
        match self.rows.get(self.selected)? {
            Row::Project(root, _) => Some(root.clone()),
            Row::Thread(t) => Some(t.root.clone()),
            _ => None,
        }
    }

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
            self.pending_edits.push_back(edit);
            return vec![];
        }
        self.busy = true;
        self.error = None;
        vec![Effect::SaveProjectEdit(edit)]
    }

    // A history request or earlier save can still own the file when a click arrives.
    pub(super) fn next_edit(&mut self) -> Vec<Effect> {
        if self.error.is_some() {
            self.pending_edits.clear();
            return vec![];
        }
        match self.pending_edits.pop_front() {
            Some(edit) => self.save(edit),
            None => vec![],
        }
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
    fn sync(
        &mut self,
        agents: &IndexMap<AgentId, AgentView>,
        active: AgentId,
        layout_changed: bool,
    ) {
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
        if self.live != threads || self.rows.is_empty() || changed || layout_changed {
            self.live = threads;
            self.rebuild();
        }
        if changed && let Some(t) = self.live.iter().find(|t| t.agent == Some(active)) {
            let target = Row::Thread(t.clone());
            self.select_target(&target);
        }
        if changed || layout_changed {
            self.reveal_selection();
        }
    }

    /*
    Purpose: Show each thread once. Preserve projects with only pins or hidden chats.
    Input: The cached live and historical sessions, newest first.
    Output: Global pins, project windows and a list of items to restore.
    */
    fn rebuild(&mut self) {
        let prefs = &self.history.prefs;
        let mut seen = HashSet::new();
        let mut pins = Vec::new();
        let mut hidden = Vec::new();
        let mut groups: IndexMap<&PathBuf, Vec<usize>> = IndexMap::new();
        for (index, t) in self.live.iter().chain(&self.history.threads).enumerate() {
            if let Some(id) = &t.id
                && !seen.insert(id)
            {
                continue;
            }
            let visible = !prefs.hidden.contains(&t.root);
            if visible {
                groups.entry(&t.root).or_default();
            }
            if t.id
                .as_ref()
                .is_some_and(|id| prefs.hidden_threads.contains(id))
            {
                hidden.push(t);
            } else if t.id.as_ref().is_some_and(|id| prefs.threads.contains(id)) {
                pins.push(Row::Thread(t.clone()));
            } else if visible {
                groups[&t.root].push(index);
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
        let mut windows = BTreeMap::new();
        let hidden_count = prefs.hidden.len() + hidden.len();
        let hidden_rows =
            usize::from(hidden_count > 0) + if self.show_hidden { hidden_count } else { 0 };
        let sizes = self.page_sizes(&groups, rows.len() + hidden_rows);
        for ((root, indices), count) in groups.into_iter().zip(sizes) {
            let badge = indices.iter().map(|&i| self.thread_at(i).status).max();
            rows.push(Row::Project(root.clone(), badge.unwrap_or_default()));
            let offset = self
                .windows
                .get(root)
                .map_or(0, |w| w.offset)
                .min(indices.len() - count);
            let start = rows.len();
            for &i in &indices[offset..offset + count] {
                rows.push(Row::Thread(self.thread_at(i).clone()));
            }
            if indices.len() > count {
                windows.insert(
                    root.clone(),
                    ThreadWindow {
                        indices,
                        offset,
                        rows: start..rows.len(),
                    },
                );
            }
        }
        if hidden_count > 0 {
            rows.push(Row::Hidden(hidden_count));
            if self.show_hidden {
                rows.extend(prefs.hidden.iter().cloned().map(Row::Restore));
                rows.extend(hidden.into_iter().cloned().map(Row::RestoreThread));
            }
        }
        // Live updates and pin edits can move a row under the keyboard cursor.
        let previous = self.rows.get(self.selected).cloned();
        self.rows = rows;
        self.windows = windows;
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        if let Some(previous) = previous {
            self.select_target(&previous);
        }
        if matches!(self.rows.get(self.selected), Some(Row::Heading(_))) {
            self.move_by(1);
        }
        self.offset = self.offset.min(self.max_offset());
    }

    fn thread_at(&self, index: usize) -> &Thread {
        if index < self.live.len() {
            &self.live[index]
        } else {
            &self.history.threads[index - self.live.len()]
        }
    }

    /*
    Purpose: Fit pages to the sidebar. Keep at least one row per expanded list.
    Input: Project groups in display order and the row count outside the groups.
    Output: The number of thread rows for each project in display order.
    Method: Give short lists their rows first. Divide the rest among the longer lists.
    */
    fn page_sizes(&self, groups: &IndexMap<&PathBuf, Vec<usize>>, reserved: usize) -> Vec<usize> {
        let mut sizes = Vec::with_capacity(groups.len());
        let mut expanded = Vec::new();
        let limit = self.height().saturating_sub(1).max(1);
        for (root, indices) in groups {
            if self.collapsed.contains(*root) || indices.is_empty() {
                sizes.push(0);
            } else if self.page_size > 0 {
                sizes.push(indices.len().min(limit).min(usize::from(self.page_size)));
            } else {
                expanded.push(sizes.len());
                sizes.push(indices.len());
            }
        }
        let mut available = self.height().saturating_sub(reserved + groups.len());
        // For equal lists, leave any extra row for the project nearer the top.
        expanded.sort_unstable_by_key(|&i| (sizes[i], std::cmp::Reverse(i)));
        for (position, &i) in expanded.iter().enumerate() {
            let share = available / (expanded.len() - position);
            sizes[i] = sizes[i].min(share.max(1));
            available = available.saturating_sub(sizes[i]);
        }
        sizes
    }

    /*
    Purpose: Keep the selected chat in view after a sort, switch or resize.
    Input: A row from the previous frame or the new active agent.
    Output: The cursor follows the same target, even outside the old window.
    */
    fn select_target(&mut self, target: &Row) {
        if let Some(index) = self.rows.iter().position(|row| row.same_target(target)) {
            self.selected = index;
            return;
        }
        let Row::Thread(t) = target else { return };
        if self.collapsed.contains(&t.root) {
            if let Some(index) = self
                .rows
                .iter()
                .position(|row| matches!(row, Row::Project(root, _) if root == &t.root))
            {
                self.selected = index;
            }
            return;
        }
        let Some(window) = self.windows.get(&t.root) else {
            return;
        };
        let Some(index) = window
            .indices
            .iter()
            .position(|&i| t.same_session(self.thread_at(i)))
        else {
            return;
        };
        let window = self.windows.get_mut(&t.root).unwrap();
        window.reveal(index);
        self.selected = window.rows.start + index - window.offset;
        self.fill_window(&t.root);
    }

    fn fill_window(&mut self, root: &Path) {
        let window = &self.windows[root];
        for (line, row) in window.rows.clone().enumerate() {
            let i = window.indices[window.offset + line];
            self.rows[row] = Row::Thread(self.thread_at(i).clone());
        }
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
