//! Purpose: Review agent edits in the Files pane for one session.
//! Input: User decisions and versioned changes from the session tracker.
//! Output: Inline diff rows and decisions for the exact changes on screen.

use agent_client_protocol as acp;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use xai_acp_lib::{AcpAgentTx, acp_send};
use xai_grok_shell::extensions::hunk_tracker::{
    REVIEW_METHOD, ReviewAction, ReviewDecision, ReviewHunk, ReviewRequest,
};
use xai_grok_shell::session::ExtMethodResult;

use super::{BrowserLayout, FileBrowserState, Focus};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    #[default]
    Hunk,
    File,
    All,
}

impl Scope {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Hunk => "Hunk",
            Self::File => "File",
            Self::All => "All",
        }
    }
}

#[derive(Default)]
pub(super) struct Review {
    pub layout_before: Option<BrowserLayout>,
    pub hunks: Vec<ReviewHunk>,
    pub selected: Option<usize>,
    pub scope: Scope,
    pub confirm: Option<ReviewDecision>,
    decision: Option<ReviewDecision>,
    receiver: Option<oneshot::Receiver<Result<Vec<ReviewHunk>, String>>>,
    session: Option<acp::SessionId>,
    last_fetch: Option<Instant>,
    pub message: Option<String>,
    pub resolving: bool,
    fetch_failed: bool,
}

impl Review {
    pub(super) fn decision_pending(&self) -> bool {
        self.resolving || self.decision.is_some()
    }

    pub(super) fn refresh_due(&mut self) {
        self.last_fetch = None;
    }
}

impl FileBrowserState {
    pub(crate) fn review_request_pending(&self) -> bool {
        self.review.receiver.is_some() || self.review.decision.is_some()
    }

    pub(crate) fn copilot(&self) -> bool {
        self.review.layout_before.is_some()
    }

    /// Purpose: Switch review on or off and restore the user's previous layout.
    /// Input: The current browser layout, selected file, and available width.
    /// Output: The same browser with a fresh preview.
    pub(super) fn toggle_copilot(&mut self) {
        self.divider.clear();
        if let Some(layout) = self.review.layout_before.take() {
            self.layout = layout;
            self.review.confirm = None;
            self.review.hunks.clear();
            self.review.selected = None;
            self.review.last_fetch = None;
        } else {
            self.review.layout_before = Some(self.layout);
            if self.layout == BrowserLayout::Full
                && self.hits.area.width >= super::layout::MIN_SPLIT_WIDTH
            {
                self.layout = BrowserLayout::Left;
            }
            if self.editor.is_none() {
                if self.preview_path.is_none()
                    && let Some(path) = self
                        .rows
                        .get(self.selected)
                        .filter(|r| !r.entry.is_directory)
                        .map(|r| r.entry.path.clone())
                {
                    self.open_preview(&path);
                }
                if self.preview_path.is_some() {
                    self.focus = Focus::Preview;
                }
                self.markdown = false;
            }
            self.review.message = Some("Loading agent changes…".into());
            self.review.last_fetch = None;
        }
        self.notice = None;
        self.rebuild_rows();
        self.rebuild_preview();
    }

    /// Purpose: Fetch changes and send decisions without blocking terminal input.
    /// Input: The active session, its channel, and the pane visibility.
    /// Output: True when a response changes the pane.
    pub(crate) fn poll_review(
        &mut self,
        session: Option<&acp::SessionId>,
        tx: &AcpAgentTx,
        visible: bool,
    ) -> bool {
        if !self.copilot() && self.review.receiver.is_none() && self.review.decision.is_none() {
            return false;
        }
        if session != self.review.session.as_ref() {
            let layout_before = self.review.layout_before;
            self.review = Review {
                layout_before,
                session: session.cloned(),
                message: layout_before.map(|_| "Loading agent changes…".into()),
                ..Review::default()
            };
            self.rebuild_rows();
            self.rebuild_preview();
        }
        let Some(session) = session else {
            let message = "Copilot needs a connected session";
            if self.review.message.as_deref() == Some(message) {
                return false;
            }
            self.review.message = Some(message.into());
            return true;
        };
        if let Some(rx) = &mut self.review.receiver {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(oneshot::error::TryRecvError::Empty) => return false,
                Err(oneshot::error::TryRecvError::Closed) => Err("Review request stopped".into()),
            };
            self.review.receiver = None;
            let resolved = std::mem::take(&mut self.review.resolving);
            if !self.copilot() {
                return false;
            }
            self.finish_review(result, resolved);
            return true;
        }
        if self.review.decision.is_none()
            && (!visible
                || !self.copilot()
                || self
                    .review
                    .last_fetch
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(2)))
        {
            return false;
        }
        let decision = self.review.decision.take();
        self.review.resolving = decision.is_some();
        self.review.last_fetch = Some(Instant::now());
        let request = ReviewRequest {
            session_id: session.clone(),
            decision,
        };
        let (sender, receiver) = oneshot::channel();
        self.review.receiver = Some(receiver);
        let tx = tx.clone();
        tokio::spawn(async move {
            let result = request_review(request, &tx)
                .await
                .map_err(|e| e.to_string());
            let _ = sender.send(result);
        });
        false
    }

    fn finish_review(&mut self, result: Result<Vec<ReviewHunk>, String>, resolved: bool) {
        match result {
            Ok(hunks) => {
                if self.review.hunks != hunks || resolved {
                    self.set_review_hunks(hunks);
                }
                if std::mem::take(&mut self.review.fetch_failed)
                    || self.review.message.as_deref() == Some("Loading agent changes…")
                {
                    self.review.message = None;
                }
            }
            Err(error) => {
                self.review.fetch_failed = !resolved;
                self.review.message = Some(error);
                self.review.confirm = None;
                if !self.review.hunks.is_empty() {
                    self.set_review_hunks(Vec::new());
                }
                if resolved {
                    self.review.last_fetch = None;
                }
            }
        }
    }

    /// Purpose: Update the tree and retain the current file and change.
    /// Input: The session's current list of agent edits.
    /// Output: New tree entries and a preview request if its diff changed.
    pub(super) fn set_review_hunks(&mut self, hunks: Vec<ReviewHunk>) {
        // Hit rectangles refer to hunk indices from the last rendered list.
        self.cancel_hover_click();
        self.hits.hunk_controls.clear();
        let selected = self
            .review
            .selected
            .and_then(|i| self.review.hunks.get(i))
            .map(|h| h.id.clone());
        if self.review.confirm.is_some() && self.review.hunks != hunks {
            self.review.confirm = None;
            self.review.message = Some("Changes updated. Review before rejecting.".into());
        }
        let current_path = self
            .preview_path
            .as_deref()
            .and_then(|p| p.strip_prefix(&self.root).ok());
        let preview_changed = self
            .review
            .hunks
            .iter()
            .enumerate()
            .filter(|(_, h)| Some(h.path.as_path()) == current_path)
            .ne(hunks
                .iter()
                .enumerate()
                .filter(|(_, h)| Some(h.path.as_path()) == current_path));
        self.review.hunks = hunks;
        self.review.selected =
            selected.and_then(|id| self.review.hunks.iter().position(|h| h.id == id));
        // Reload directory entries, including a file that was restored or removed.
        self.refresh_tree();
        if preview_changed
            && self.editor.is_none()
            && let Some(path) = self.preview_path.clone()
        {
            self.open_preview(&path);
        }
        if self.preview_path.is_none() && self.editor.is_none() && !self.review.hunks.is_empty() {
            self.jump_review(0);
        } else {
            self.select_file_hunk();
        }
    }

    pub(super) fn select_file_hunk(&mut self) {
        let relative = self
            .preview_path
            .as_deref()
            .and_then(|p| p.strip_prefix(&self.root).ok());
        if !self
            .review
            .selected
            .and_then(|i| self.review.hunks.get(i))
            .is_some_and(|h| Some(h.path.as_path()) == relative)
        {
            self.review.selected = self
                .review
                .hunks
                .iter()
                .position(|h| Some(h.path.as_path()) == relative);
        }
    }

    pub(super) fn navigate_review(&mut self, forward: bool) {
        let len = self.review.hunks.len();
        if len == 0 || self.editor.is_some() {
            return;
        }
        let index = match (self.review.selected, forward) {
            (Some(i), true) => (i + 1) % len,
            (Some(i), false) => (i + len - 1) % len,
            (None, true) => 0,
            (None, false) => len - 1,
        };
        self.jump_review(index);
    }

    fn jump_review(&mut self, index: usize) {
        let path = self.root.join(&self.review.hunks[index].path);
        self.review.selected = Some(index);
        self.focus = Focus::Preview;
        self.markdown = false;
        self.jump_to_hunk = true;
        for dir in path
            .ancestors()
            .skip(1)
            .take_while(|dir| dir.starts_with(&self.root))
            .map(Path::to_owned)
            .collect::<Vec<_>>()
        {
            if self.expanded.insert(dir.clone()) {
                self.load_directory(&dir);
            }
        }
        self.rebuild_rows();
        if let Some(i) = self.rows.iter().position(|row| row.entry.path == path) {
            self.select(i);
        }
        if self.preview_path.as_ref() != Some(&path) {
            self.open_preview(&path);
        } else {
            self.rebuild_preview();
        }
    }

    pub(super) fn cycle_scope(&mut self) {
        // Replace the toolbar's labelled bulk targets on the next frame.
        self.hits
            .controls
            .retain(|(_, key)| !matches!(key, 'K' | 'X'));
        self.review.scope = match self.review.scope {
            Scope::Hunk => Scope::File,
            Scope::File => Scope::All,
            Scope::All => Scope::Hunk,
        };
    }

    /// Purpose: Capture the exact hunks covered by one decision.
    /// Input: The action, selected scope, and visible version of each hunk.
    /// Output: A queued decision or a bulk rejection prompt.
    pub(super) fn decide(&mut self, action: ReviewAction, scope: Scope) {
        if self.review.decision_pending() || self.editor.is_some() || self.editor_choice.is_some() {
            return;
        }
        if self.preview_pending && scope != Scope::All {
            self.review.message = Some("Wait for the file preview".into());
            return;
        }
        let file = self
            .preview_path
            .as_deref()
            .and_then(|p| p.strip_prefix(&self.root).ok());
        let hunks: Vec<_> = self
            .review
            .hunks
            .iter()
            .enumerate()
            .filter(|(i, h)| match scope {
                Scope::All => true,
                Scope::File => Some(h.path.as_path()) == file,
                Scope::Hunk => Some(*i) == self.review.selected && Some(h.path.as_path()) == file,
            })
            .map(|(_, h)| h.clone())
            .collect();
        if hunks.is_empty() {
            self.review.message = Some("No pending agent changes in this scope".into());
            return;
        }
        let decision = ReviewDecision { hunks, action };
        self.review.message = None;
        self.notice = None;
        if action == ReviewAction::Reject && scope != Scope::Hunk {
            self.review.confirm = Some(decision);
        } else {
            self.review.decision = Some(decision);
        }
    }

    pub(super) fn confirm_review(&mut self, yes: bool) {
        if let Some(decision) = self.review.confirm.take()
            && yes
        {
            self.review.decision = Some(decision);
        }
    }
}

async fn request_review(
    request: ReviewRequest,
    tx: &AcpAgentTx,
) -> anyhow::Result<Vec<ReviewHunk>> {
    let params = serde_json::value::to_raw_value(&request)?;
    let response = acp_send(acp::ExtRequest::new(REVIEW_METHOD, params.into()), tx).await?;
    let envelope: ExtMethodResult<Vec<ReviewHunk>> = serde_json::from_str(response.0.get())?;
    if let Some(error) = envelope.error {
        anyhow::bail!(
            "{}",
            error
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| error.to_string())
        );
    }
    envelope
        .result
        .ok_or_else(|| anyhow::anyhow!("Missing review response"))
}
