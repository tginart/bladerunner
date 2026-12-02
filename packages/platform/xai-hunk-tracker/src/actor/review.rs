//! Purpose: Settle only the agent edits that the user saw in Files.
//! Input: The reviewed hunk IDs, positions, text, and decision.
//! Output: The pending edits or a stale review error.
//! Note: The tracker can retain a hunk ID after its text changes.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::HunkTrackerActor;
use super::file_utils::{classify_string, read_file_bounded};
use super::state::{FileContentState, FileHunkState, WatchedReview};
use crate::diff::{compute_hunks, hunks_match_content, patch_lines};
use crate::{Hunk, HunkAction, HunkActionError, HunkSource, ReviewHunk};

impl FileHunkState {
    /// Keep the prior review evidence for one distinct disk change.
    /// Duplicate notifications describe the same transition and preserve the evidence.
    pub(super) fn remember_before_watch(&mut self, next: &FileContentState) {
        if &self.current_content != next {
            self.watched_review = self
                .current_content
                .as_str()
                .filter(|_| !self.reviewable.is_empty())
                .map(|text| WatchedReview {
                    previous_text: text.to_owned(),
                    without_agent_edits: self.without_agent_edits(),
                });
        }
    }

    /// Purpose: Recover the user's version of this file, including its existence.
    /// Input: Current file content and the hunks that can be reversed safely.
    /// Output: The file state after removal of just the pending agent edits.
    fn without_agent_edits(&self) -> FileContentState {
        if !self.hunks.is_empty() && self.hunks.iter().all(|h| self.reviewable.contains(&h.id)) {
            return self.baseline.clone();
        }
        let Some(current) = self.current_content.as_str() else {
            return self.current_content.clone();
        };
        let hunks = self
            .hunks
            .iter()
            .filter(|h| self.reviewable.contains(&h.id))
            .map(Arc::as_ref)
            .collect();
        FileContentState::Full(revert_text_hunks(current.to_owned(), hunks))
    }

    /// Purpose: Recover the user's text when the tool saw an edit the watcher missed.
    /// Input: The tool's before-image and pending edits relative to the same baseline.
    /// Output: The before-image with only confirmed agent edits reversed.
    fn recover_review_base(&self, path: &Path, before: FileContentState) -> FileContentState {
        if self.reviewable.is_empty() {
            return before;
        }
        let FileContentState::Full(baseline) = &self.baseline else {
            return before;
        };
        let FileContentState::Full(text) = before else {
            return before;
        };
        let observed = compute_hunks(path, baseline, &text, HunkSource::External);
        let confirmed = observed
            .iter()
            .filter(|candidate| {
                self.hunks.iter().any(|h| {
                    self.reviewable.contains(&h.id)
                        && h.line_info.old_start == candidate.line_info.old_start
                        && hunks_match_content(h, candidate)
                })
            })
            .collect();
        FileContentState::Full(revert_text_hunks(text, confirmed))
    }
}

impl HunkTrackerActor {
    /// Purpose: Find the user's version before a tool write.
    /// Input: The tool's before-image, after-image, and last filesystem observation.
    /// Output: A file state, or None if the tracker must use its initial baseline.
    pub(super) fn before_agent_edits(
        &mut self,
        path: &Path,
        previous: Option<&str>,
        after: &FileContentState,
    ) -> Option<FileContentState> {
        let Some(state) = self.file_states.get_mut(path) else {
            return previous.map(|s| classify_string(s.to_owned()));
        };
        if let Some(watch) = state.watched_review.take()
            && &state.current_content == after
            && previous == Some(watch.previous_text.as_str())
        {
            return Some(watch.without_agent_edits);
        }
        if let Some(text) = previous
            && Some(text) != state.current_content.as_str()
        {
            return Some(state.recover_review_base(path, classify_string(text.to_owned())));
        }
        if previous.is_none()
            && !state.is_agent_file
            && state.baseline == FileContentState::Missing
            && &state.current_content == after
        {
            // AllDirty already observed this creation.
            return Some(FileContentState::Missing);
        }
        Some(state.without_agent_edits())
    }

    /// Only offer hunks that the user can reverse without also reversing a human edit.
    pub(super) fn record_reviewable(&mut self, path: &Path, before: Option<&FileContentState>) {
        let state = self
            .file_states
            .get_mut(path)
            .expect("agent write has a file state");
        let before = before.unwrap_or(&state.baseline);
        // Hunk IDs can survive a manual edit. Rebuild eligibility from the tool evidence.
        state.reviewable.clear();
        let delta = if before == &state.baseline {
            None
        } else if let (Some(before), Some(after), Some(_)) = (
            before.as_str(),
            state.current_content.as_str(),
            state.baseline.as_str(),
        ) {
            Some(compute_hunks(path, before, after, HunkSource::External))
        } else {
            // A whole-file creation or deletion also changes whether the file exists.
            return;
        };
        for h in &state.hunks {
            if h.source.is_agent_edit()
                && delta.as_ref().is_none_or(|changes| {
                    changes.iter().any(|d| {
                        d.line_info.new_start == h.line_info.new_start
                            && d.old_text == h.old_text
                            && d.new_text == h.new_text
                    })
                })
            {
                state.reviewable.insert(h.id.clone());
            }
        }
    }

    /// Purpose: Validate the entire decision before the first write.
    /// Input: The reviewed text, positions, and action for each target.
    /// Output: The pending hunks after the action or the first error.
    pub(super) async fn review(
        &mut self,
        decision: Option<(Vec<ReviewHunk>, HunkAction)>,
    ) -> Result<Vec<ReviewHunk>, HunkActionError> {
        if let Some((targets, action)) = decision {
            let mut files = BTreeMap::<PathBuf, Vec<Arc<Hunk>>>::new();
            let mut seen = HashSet::new();
            for target in targets {
                let path = self.working_dir.join(&target.path);
                let state = self
                    .file_states
                    .get(&path)
                    .ok_or(HunkActionError::StaleReview)?;
                let h = state
                    .hunks
                    .iter()
                    .find(|h| {
                        state.reviewable.contains(&h.id)
                            && h.id == target.id
                            && h.line_info == target.line_info
                            && h.old_text == target.old_text
                            && h.new_text == target.new_text
                    })
                    .ok_or(HunkActionError::StaleReview)?;
                if !seen.insert(h.id.clone()) {
                    return Err(HunkActionError::StaleReview);
                }
                files.entry(path).or_default().push(h.clone());
            }
            // Validate every file before settling the first one. Recheck at write time
            // since unrelated files can change while a large review is in progress.
            for path in files.keys() {
                self.check_review_disk(path).await?;
            }
            for (path, hunks) in files {
                self.check_review_disk(&path).await?;
                self.apply_action_batch(&[(path, hunks)], action).await?;
            }
        }
        Ok(self.pending_review())
    }

    fn pending_review(&self) -> Vec<ReviewHunk> {
        let mut result = Vec::new();
        for (path, state) in &self.file_states {
            let Ok(relative) = path.strip_prefix(&self.working_dir) else {
                continue;
            };
            for h in &state.hunks {
                if state.reviewable.contains(&h.id) {
                    result.push(ReviewHunk {
                        path: relative.to_owned(),
                        id: h.id.clone(),
                        line_info: h.line_info.clone(),
                        old_text: h.old_text.clone(),
                        new_text: h.new_text.clone(),
                    });
                }
            }
        }
        result.sort_by(|a, b| {
            (&a.path, a.line_info.new_start).cmp(&(&b.path, b.line_info.new_start))
        });
        result
    }

    async fn check_review_disk(&mut self, path: &Path) -> Result<(), HunkActionError> {
        let matches = match tokio::fs::symlink_metadata(path).await {
            Ok(meta) if meta.is_file() => {
                self.file_states[path].current_content.as_str().is_some()
                    && read_file_bounded(path).await == self.file_states[path].current_content
            }
            Ok(_) => return Err(HunkActionError::StaleReview),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.file_states[path].current_content == super::state::FileContentState::Missing
            }
            Err(source) => {
                return Err(HunkActionError::ReadError {
                    path: path.into(),
                    source,
                });
            }
        };
        if !matches {
            self.handle_file_change(path.to_owned()).await;
            return Err(HunkActionError::StaleReview);
        }
        Ok(())
    }
}

fn revert_text_hunks(mut text: String, mut hunks: Vec<&Hunk>) -> String {
    // Apply later hunks first so earlier line coordinates remain valid.
    hunks.sort_by_key(|h| std::cmp::Reverse(h.line_info.new_start));
    for h in hunks {
        text = patch_lines(
            &text,
            h.line_info.new_start,
            h.line_info.new_count,
            h.old_text.as_deref().unwrap_or_default(),
        );
    }
    text
}
