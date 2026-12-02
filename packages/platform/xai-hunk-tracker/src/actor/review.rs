//! Purpose: Settle only the agent edits that the user saw in Files.
//! Input: The reviewed hunk IDs, positions, text, and decision.
//! Output: The pending edits or a stale review error.
//! Note: The tracker can retain a hunk ID after its text changes.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::HunkTrackerActor;
use super::file_utils::read_file_bounded;
use crate::diff::{compute_hunks, patch_lines};
use crate::{Hunk, HunkAction, HunkActionError, HunkSource, ReviewHunk};

impl HunkTrackerActor {
    /// Reconstruct the text before pending agent edits, including intervening user edits.
    pub(super) fn before_agent_edits(&self, path: &Path, previous: Option<&str>) -> Option<String> {
        let state = self.file_states.get(path);
        let tracked = state.and_then(|s| s.current_content.as_str());
        let before = previous.or(tracked)?;
        if Some(before) == tracked
            && let Some(state) = state
        {
            if !state.hunks.is_empty()
                && state.hunks.iter().all(|h| state.reviewable.contains(&h.id))
            {
                return Some(state.baseline.as_str().unwrap_or_default().to_owned());
            }
            let mut text = before.to_owned();
            let mut hunks: Vec<_> = state
                .hunks
                .iter()
                .filter(|h| state.reviewable.contains(&h.id))
                .collect();
            hunks.sort_by_key(|h| std::cmp::Reverse(h.line_info.new_start));
            for h in hunks {
                text = patch_lines(
                    &text,
                    h.line_info.new_start,
                    h.line_info.new_count,
                    h.old_text.as_deref().unwrap_or_default(),
                );
            }
            return Some(text);
        }
        Some(before.to_owned())
    }

    /// Only offer hunks that the user can reverse without also reversing a human edit.
    pub(super) fn record_reviewable(&mut self, path: &Path, before: Option<&str>, after: &str) {
        let state = self
            .file_states
            .get_mut(path)
            .expect("agent write has a file state");
        let baseline = state.baseline.as_str().unwrap_or_default();
        let before = before.unwrap_or(baseline);
        let delta =
            (before != baseline).then(|| compute_hunks(path, before, after, HunkSource::External));
        for h in &state.hunks {
            if h.source.is_agent_edit()
                && !state.reviewable.contains(&h.id)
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
