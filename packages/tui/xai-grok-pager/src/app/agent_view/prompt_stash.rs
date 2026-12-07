//! Purpose: Preserve one composer draft and its attachment ownership.
//! Input: A stash chord, a clear action, or a confirmed submit.
//! Output: An empty composer or the restored draft.
//! Adapted from xai-org/grok-build 2bdd1d6 (Apache-2.0).
//! One composer draft set aside for later, stashed by Ctrl+S / Alt+S or by a double-Esc clear.
//! The chord on an empty composer brings it back, and a chord stash also returns on its own after the next prompt is sent.
//! Ctrl+Z pressed right after the stash pops it.
//!
//! `prompt.rs` routes the chord here; `dispatch::prompt` calls the post-send restore.

use super::{AgentView, PromptInputMode, PromptMode};
use crate::app::app_view::InputOutcome;
use crate::views::prompt_widget::StashedPrompt;
use crossterm::event::KeyEvent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StashCause {
    /// Stashed with Ctrl+S or Alt+S: restores automatically.
    Chord,
    /// Cleared with double-Esc: only the chord brings it back.
    ClearedDraft,
}

/// Carries the input mode it was typed in, so a `!` shell draft restores as one.
#[derive(Debug)]
pub struct PromptStashEntry {
    pub prompt: StashedPrompt,
    pub input_mode: PromptInputMode,
    pub cause: StashCause,
    pub undo_armed: bool,
}

impl PromptStashEntry {
    pub(in crate::app) fn history_text(&self) -> String {
        prompt_history_text(&self.prompt.text, self.input_mode)
    }
}

/// A draft as prompt history stores it. `populate_prompt_from_history` reads the `! ` prefix back into shell mode, so a shell draft must carry it.
pub(in crate::app) fn prompt_history_text(text: &str, input_mode: PromptInputMode) -> String {
    let text = text.trim();
    match input_mode {
        PromptInputMode::Bash if !text.is_empty() => format!("! {text}"),
        _ => text.to_owned(),
    }
}

/// Top-border caption shown while a draft sits in the stash.
const STASH_CAPTION: &str = "Stashed";

impl AgentView {
    /// The prompt's top-border caption: the stash label, the `/rename` title, or both joined the way the bottom info line joins its parts.
    pub(super) fn prompt_caption(&self) -> Option<String> {
        // Sanitized here, at the last step before paint, so no display_name path can inject CSI/OSC into the prompt chrome.
        let title = self
            .display_name
            .as_deref()
            .map(|s| crate::views::session_title::sanitize_display_text(s).into_owned());

        let caption = if self.prompt_stash.is_some() {
            Some(STASH_CAPTION)
        } else if !self.recovered_drafts.is_empty() {
            Some("Recovered draft")
        } else {
            None
        };
        match (caption, title) {
            (Some(caption), Some(title)) => Some(format!("{caption} · {title}")),
            (Some(caption), None) => Some(caption.to_owned()),
            (None, title) => title,
        }
    }

    /// Move the composer into the single stash slot. The composer stays in its current `!`/`#` mode; only the chord resets that.
    pub(in crate::app) fn stash_prompt_draft(&mut self, cause: StashCause) {
        if self.prompt.text().is_empty() && self.prompt.images.is_empty() {
            return;
        }

        let entry = PromptStashEntry {
            prompt: self.prompt.stash(),
            input_mode: self.prompt_input_mode,
            cause,
            undo_armed: true,
        };
        self.prompt.set_text("");
        // Or undo puts the draft back while the slot still holds it, and the next send restores a second copy over the top
        self.prompt.clear_history();

        // A second stash discards the draft in the slot
        self.prompt_stash = Some(entry);

        self.note_stash_change_in_minimal(
            "Draft stashed. Press the stash key again to restore it.",
        );
    }

    /// An explicit stash means "get this out of my way", so the composer drops its `!`/`#` mode too.
    /// The queued-edit guard sits here, not at the key, so a deferred chord cannot stash a row the queue borrowed meanwhile.
    pub(super) fn stash_draft_from_chord(&mut self) {
        if !matches!(self.prompt_mode, PromptMode::Normal) {
            return;
        }

        self.stash_prompt_draft(StashCause::Chord);
        self.prompt_input_mode = PromptInputMode::Normal;
    }

    /// The router drains the flag and restores the stash, so a handler that rejects the action never triggers a restore.
    pub(in crate::app) fn note_draft_consumed(&mut self) {
        self.draft_consumed = true;
    }

    pub(in crate::app) fn take_draft_consumed(&mut self) -> bool {
        std::mem::take(&mut self.draft_consumed)
    }

    /// Called at the end of the send dispatch, once everything else has consumed the composer.
    /// A queued edit, a mid-send draft, or a `!`/`#` composer is never overwritten.
    pub(in crate::app) fn auto_restore_stash_after_send(&mut self) {
        if !self.composer_is_idle_and_empty() {
            return;
        }
        if let Some(entry) = self.prompt_stash.take_if(|e| e.cause == StashCause::Chord) {
            self.restore_stash_entry(entry);
            self.note_stash_change_in_minimal("Stashed draft restored.");
        } else if let Some(index) = self
            .recovered_drafts
            .iter()
            .position(|draft| self.btw_draft_matches_binding(draft))
        {
            let draft = self
                .recovered_drafts
                .remove(index)
                .expect("matching recovery index");
            self.restore_recovered_draft(draft);
        }
    }

    /// A browse that commits the stashed draft is a pop: two live copies means the next send restores what the user just sent.
    /// The browse carries text only, so this also hands back the images and chips it dropped.
    pub(super) fn reclaim_stash_recalled_into_composer(&mut self) {
        let composer = prompt_history_text(self.prompt.text(), self.prompt_input_mode);
        let Some(entry) = self.prompt_stash.take_if(|e| e.history_text() == composer) else {
            return;
        };

        // The browse owns where the cursor sits; only the attachments come back.
        let cursor = self.prompt.cursor();
        self.prompt.restore(entry.prompt);
        self.prompt.set_cursor(cursor);
    }

    /// The stash chord toggles: a draft goes into the slot, an empty composer takes it back.
    /// Declines the key with nothing to stash or restore, and during a queued edit, where it would strand the edit lock.
    pub(super) fn handle_stash_prompt_key(&mut self) -> InputOutcome {
        if !matches!(self.prompt_mode, PromptMode::Normal) {
            return InputOutcome::Unchanged;
        }

        // A pasted image is still landing off-thread, so neither direction can run yet
        // Stashing would drop the chip into the emptied composer, and popping would merge it into the draft coming back
        // Wait, then let the chord read the settled composer
        if self.paste_probe_in_flight > 0 {
            self.deferred_send = Some(super::AgentDeferredSend::Stash);
            return InputOutcome::Changed;
        }

        if !self.prompt.text().is_empty() || !self.prompt.images.is_empty() {
            self.stash_draft_from_chord();
            return InputOutcome::Changed;
        }

        let Some(entry) = self.prompt_stash.take() else {
            if let Some(draft) = self.recovered_drafts.pop_front() {
                self.restore_recovered_draft(draft);
                return InputOutcome::Changed;
            }
            return InputOutcome::Unchanged;
        };

        self.restore_stash_entry(entry);
        self.note_stash_change_in_minimal("Stashed draft restored.");
        InputOutcome::Changed
    }

    /// Ctrl+Z as the first key after a stash pops the slot; `None` leaves the key to the widget.
    pub(super) fn pop_stash_on_undo_key(&mut self, key: &KeyEvent) -> Option<InputOutcome> {
        // A bracketed paste lands without a key press
        let composer_untouched = self.prompt.text().is_empty() && self.prompt.images.is_empty();
        if !crate::input::key::is_undo_key(key)
            || self.paste_probe_in_flight > 0
            || !composer_untouched
        {
            return None;
        }

        match self.handle_stash_prompt_key() {
            InputOutcome::Unchanged => None,
            outcome => {
                // The restore pushed a checkpoint; a held Ctrl+Z must stop here
                self.prompt.clear_history();
                Some(outcome)
            }
        }
    }

    /// Minimal mode draws no prompt border and never renders toasts, so a scrollback line is the only surface left.
    fn note_stash_change_in_minimal(&mut self, text: &str) {
        if self.is_minimal_mode() {
            crate::app::mode_switch::push_block_behind_live_stream(
                &mut self.scrollback,
                crate::scrollback::block::RenderBlock::system(text),
            );
        }
    }

    fn composer_is_idle_and_empty(&self) -> bool {
        matches!(self.prompt_mode, PromptMode::Normal)
            && self.prompt_input_mode == PromptInputMode::Normal
            && self.prompt.text().is_empty()
            && self.prompt.images.is_empty()
    }

    /// Purpose: Recover an admitted side question without replacing newer input.
    /// Input: The original text, chips, and attachment file owners.
    /// Output: The restored composer, or a retained draft for the next empty composer.
    pub(crate) fn recover_prompt_draft(&mut self, draft: crate::app::actions::BtwDraft) {
        let matches_binding = self.btw_draft_matches_binding(&draft);
        let can_restore = matches_binding
            && self.composer_is_idle_and_empty()
            && self.external_prompt_editor_access(self.is_minimal_mode())
                == super::ExternalPromptEditorAccess::Ready;
        if can_restore {
            self.restore_recovered_draft(draft);
        } else {
            self.recovered_drafts.push_back(draft);
            let message = if matches_binding {
                "Side-question draft kept. It returns after your next prompt, or use the stash key on an empty composer."
            } else {
                "Previous-session side-question draft kept. Use the stash key on an empty composer to recover it."
            };
            self.note_stash_change_in_minimal(message);
            if !self.is_minimal_mode() {
                self.show_toast(message);
            }
        }
    }

    pub(crate) fn btw_draft_matches_binding(&self, draft: &crate::app::actions::BtwDraft) -> bool {
        self.session.session_id.as_ref() == Some(&draft.session_id)
            && self.session_binding_epoch == draft.session_binding_epoch
    }

    fn restore_recovered_draft(&mut self, draft: crate::app::actions::BtwDraft) {
        self.prompt_input_mode = PromptInputMode::Normal;
        self.prompt.restore(draft.prompt);
        self.prompt.clear_history();
        self.prompt.refresh_slash(&self.session.models);
        self.note_stash_change_in_minimal("Side-question draft restored.");
    }

    fn restore_stash_entry(&mut self, entry: PromptStashEntry) {
        self.prompt_input_mode = entry.input_mode;
        self.prompt.restore(entry.prompt);
        self.prompt.set_cursor(self.prompt.text().len());
        self.prompt.refresh_slash(&self.session.models);
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_fixtures;
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn stash_round_trips_text_mode_and_both_chords() {
        for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            let mut agent = test_fixtures::make_agent();
            agent.prompt_input_mode = PromptInputMode::Bash;
            agent.prompt.set_text("git status");
            let chord = KeyEvent::new(KeyCode::Char('s'), modifiers);
            agent.handle_prompt_key_for_test(&chord);
            assert_eq!(agent.prompt.text(), "");
            assert_eq!(agent.prompt_input_mode, PromptInputMode::Normal);
            agent.handle_prompt_key_for_test(&chord);
            assert_eq!(agent.prompt.text(), "git status");
            assert_eq!(agent.prompt_input_mode, PromptInputMode::Bash);
            assert!(agent.prompt_stash.is_none());
        }
    }

    /// Purpose: Verify a stash notice cannot close a live minimal reply.
    /// Input: An active reply and a composer draft.
    /// Output: The notice precedes the reply, which remains active.
    #[test]
    fn minimal_stash_notice_stays_before_the_live_reply() {
        let mut agent = test_fixtures::make_agent();
        agent
            .prompt
            .set_screen_mode(crate::app::ScreenMode::Minimal);
        agent.prompt.set_text("save this draft");
        let stream =
            agent
                .scrollback
                .push_block(crate::scrollback::block::RenderBlock::agent_message(
                    "partial reply",
                ));
        agent.scrollback.set_last_running(true);
        agent.handle_stash_prompt_key();
        assert!(agent.prompt_stash.is_some());
        assert_eq!(agent.scrollback.entry(1).unwrap().id, stream);
        assert!(agent.scrollback.entry(1).unwrap().is_running);
        assert!(matches!(
            &agent.scrollback.entry(0).unwrap().block,
            crate::scrollback::block::RenderBlock::System(_)
        ));
    }

    #[test]
    fn stash_waits_for_paste_and_preserves_queue_edit() {
        let mut agent = test_fixtures::make_agent();
        agent.prompt.set_text("draft");
        agent.paste_probe_in_flight = 1;
        agent.handle_stash_prompt_key();
        assert!(agent.prompt_stash.is_none());
        assert_eq!(
            agent.deferred_send,
            Some(super::super::AgentDeferredSend::Stash)
        );
        agent.paste_probe_in_flight = 0;
        agent.prompt_mode = PromptMode::EditingQueued {
            id: 1,
            original: "queue".to_owned(),
            server_id: None,
            kind: crate::app::agent::QueueEntryKind::Prompt,
        };
        let deferred = agent.take_deferred_send_after_paste().unwrap();
        assert!(agent.build_deferred_send_action(deferred).is_none());
        assert_eq!(agent.prompt.text(), "draft");
        assert!(agent.prompt_stash.is_none());
    }

    #[test]
    fn stash_restores_after_send_but_clear_and_live_drafts_survive() {
        let mut agent = test_fixtures::make_agent();
        agent.prompt.set_text("saved");
        agent.stash_draft_from_chord();
        agent.prompt.set_text("newer draft");
        agent.auto_restore_stash_after_send();
        assert_eq!(agent.prompt.text(), "newer draft");
        agent.prompt.set_text("");
        agent.auto_restore_stash_after_send();
        assert_eq!(agent.prompt.text(), "saved");
        agent.stash_prompt_draft(StashCause::ClearedDraft);
        agent.auto_restore_stash_after_send();
        assert_eq!(agent.prompt.text(), "");
        agent.handle_stash_prompt_key();
        assert_eq!(agent.prompt.text(), "saved");
    }

    #[test]
    fn stash_undo_is_single_use_and_captions_are_sanitized() {
        let mut agent = test_fixtures::make_agent();
        agent.display_name = Some("hello\x1b[2J".to_owned());
        agent.prompt.set_text("saved");
        agent.handle_prompt_key_for_test(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(
            agent
                .prompt_caption()
                .unwrap()
                .starts_with("Stashed · hello")
        );
        assert!(!agent.prompt_caption().unwrap().contains('\x1b'));
        agent.handle_prompt_key_for_test(&KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(agent.prompt.text(), "saved");
        assert!(agent.prompt_stash.is_none());
    }
    #[test]
    fn stash_moves_image_ownership_and_replacement_reclaims_staged_files() {
        let mut agent = test_fixtures::make_agent();
        let path = std::env::temp_dir().join(format!("bladerunner-stash-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, [1, 2, 3]).unwrap();
        let image = crate::prompt_images::PastedImage {
            element_id: xai_ratatui_textarea::ElementId::from_raw(0),
            display_number: 0,
            mime_type: "image/png".to_owned(),
            dimensions: Some((8, 8)),
            byte_len: 3,
            encoded_bytes: Some(vec![1, 2, 3].into()),
            source_path: None,
            staged_temp_path: Some(path.clone()),
            session_image_path: None,
            preview: crate::prompt_images::PromptImagePreview::default(),
        };
        agent.prompt.insert_image(image).unwrap();
        agent.stash_draft_from_chord();
        assert!(agent.prompt.images.is_empty());
        assert!(path.exists());
        assert_eq!(agent.prompt_stash.as_ref().unwrap().prompt.images.len(), 1);
        agent.handle_stash_prompt_key();
        assert_eq!(agent.prompt.images.len(), 1);
        assert!(path.exists());
        agent.stash_draft_from_chord();
        agent.prompt.set_text("replacement");
        agent.stash_draft_from_chord();
        assert!(!path.exists());
    }
}
