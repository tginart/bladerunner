//! External-editor request and prompt-draft lifecycle.
//!
//! Prompt files are materialized at TTY handoff and removed by `Drop`.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::app::agent::AgentId;
use crate::app::app_view::{ActiveView, AppView};
use crate::scrollback::block::RenderBlock;

const PROMPT_EDITOR_MAX_BYTES: u64 = 4 * 1024 * 1024;
pub(crate) const VOICE_MESSAGE: &str =
    "External prompt editing is not available while voice input is active.";
pub(crate) const PASTE_MESSAGE: &str =
    "External prompt editing is not available while a paste is still being processed.";
pub(crate) const OWNERSHIP_MESSAGE: &str =
    "External prompt editing was cancelled because another input surface became active.";
const PROMPT_EDITOR_PREPARE_FAILURE: &str =
    "Could not open the draft in an external editor; the original draft was kept.";
const PROMPT_EDITOR_FAILURE: &str = "External prompt editor failed; the original draft was kept.";
const PROMPT_EDITOR_NONZERO: &str =
    "External prompt editor exited unsuccessfully; the original draft was kept.";
const PROMPT_EDITOR_INVALID_UTF8: &str =
    "External prompt editor saved invalid UTF-8; the original draft was kept.";
const PROMPT_EDITOR_TOO_LARGE: &str =
    "External prompt editor saved a draft larger than 4 MiB; the original draft was kept.";
const PROMPT_EDITOR_STALE: &str =
    "The draft changed while the external editor was open; the newer draft was kept.";

#[derive(Clone, Debug)]
pub(crate) enum PendingEditorRequest {
    /// Edit an agents/personas configuration file, then refresh its modal tab.
    ConfigFile {
        path: PathBuf,
        refresh_agents_modal: Option<crate::views::agents_modal::AgentsTab>,
    },
    /// Edit a composer draft while its attachment markers retain file ownership.
    PromptDraft {
        agent_id: AgentId,
        original_text: String,
    },
}

pub(crate) struct EditorLaunch {
    pub(crate) argv: Vec<String>,
    pub(crate) path: PathBuf,
}

pub(crate) enum PreparedEditorRequest {
    ConfigFile {
        launch: EditorLaunch,
        refresh_agents_modal: Option<crate::views::agents_modal::AgentsTab>,
    },
    PromptDraft {
        launch: EditorLaunch,
        agent_id: AgentId,
        original_text: String,
        file: PromptEditorFile,
    },
}

impl PreparedEditorRequest {
    pub(crate) fn launch(&self) -> &EditorLaunch {
        match self {
            Self::ConfigFile { launch, .. } | Self::PromptDraft { launch, .. } => launch,
        }
    }
}

pub(crate) struct PromptEditorFile {
    path: PathBuf,
}

impl PromptEditorFile {
    fn create(text: &str) -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("grok-prompt-{}.md", uuid::Uuid::new_v4()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        let owner = Self { path };
        file.write_all(text.as_bytes())?;
        file.flush()?;
        Ok(owner)
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn read(&self) -> Result<String, &'static str> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // The editor can replace the path. Refuse links and avoid a blocking
            // FIFO open before the handle's file type can be checked.
            options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        }
        let file = options
            .open(&self.path)
            .map_err(|_| PROMPT_EDITOR_FAILURE)?;
        let metadata = file.metadata().map_err(|_| PROMPT_EDITOR_FAILURE)?;
        if !metadata.is_file() {
            return Err(PROMPT_EDITOR_FAILURE);
        }
        if metadata.len() > PROMPT_EDITOR_MAX_BYTES {
            return Err(PROMPT_EDITOR_TOO_LARGE);
        }
        let mut bytes = Vec::new();
        file.take(PROMPT_EDITOR_MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| PROMPT_EDITOR_FAILURE)?;
        if bytes.len() as u64 > PROMPT_EDITOR_MAX_BYTES {
            return Err(PROMPT_EDITOR_TOO_LARGE);
        }
        String::from_utf8(bytes).map_err(|_| PROMPT_EDITOR_INVALID_UTF8)
    }
}

impl Drop for PromptEditorFile {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, path = %self.path.display(), "external prompt editor: cleanup failed");
        }
    }
}

fn parse_editor_argv(command: &str) -> Result<Vec<String>, String> {
    shlex::split(command)
        .filter(|parts| parts.first().is_some_and(|program| !program.is_empty()))
        .ok_or_else(|| "could not parse $VISUAL or $EDITOR".to_owned())
}

fn resolve_editor_argv(visual: Option<&str>, editor: Option<&str>) -> Result<Vec<String>, String> {
    let command = visual
        .filter(|value| !value.trim().is_empty())
        .or_else(|| editor.filter(|value| !value.trim().is_empty()))
        .unwrap_or("vi");
    parse_editor_argv(command)
}

fn editor_argv() -> Result<Vec<String>, String> {
    let visual = std::env::var("VISUAL").ok();
    let editor = std::env::var("EDITOR").ok();
    resolve_editor_argv(visual.as_deref(), editor.as_deref())
}

/// Revalidate immediately before creating a prompt file.
fn revalidate(app: &mut AppView, request: PendingEditorRequest) -> Option<PendingEditorRequest> {
    let agent_id = match &request {
        PendingEditorRequest::PromptDraft { agent_id, .. } => *agent_id,
        PendingEditorRequest::ConfigFile { .. } => return Some(request),
    };
    let access = app
        .agents
        .get(&agent_id)
        .map(|agent| agent.external_prompt_editor_access(app.screen_mode.is_minimal()));
    let message = if !matches!(app.active_view, ActiveView::Agent(id) if id == agent_id) {
        Some(OWNERSHIP_MESSAGE)
    } else if app.voice_recording_target()
        == Some(crate::app::app_view::VoiceTarget::Agent(agent_id))
    {
        Some(VOICE_MESSAGE)
    } else {
        match access {
            Some(crate::app::agent_view::ExternalPromptEditorAccess::Ready) => None,
            Some(crate::app::agent_view::ExternalPromptEditorAccess::PastePending) => {
                Some(PASTE_MESSAGE)
            }
            Some(crate::app::agent_view::ExternalPromptEditorAccess::OwnedElsewhere) => {
                Some(OWNERSHIP_MESSAGE)
            }
            None => return None,
        }
    };
    if let Some(message) = message {
        report_prompt_failure(app, agent_id, message);
        None
    } else {
        Some(request)
    }
}

pub(crate) fn prepare(
    app: &mut AppView,
    request: PendingEditorRequest,
) -> Result<Option<PreparedEditorRequest>, PrepareError> {
    let Some(request) = revalidate(app, request) else {
        return Ok(None);
    };
    let argv = match editor_argv() {
        Ok(argv) => argv,
        Err(message) => {
            return Err(PrepareError { request, message });
        }
    };
    match request {
        PendingEditorRequest::ConfigFile {
            path,
            refresh_agents_modal,
        } => Ok(Some(PreparedEditorRequest::ConfigFile {
            launch: EditorLaunch { argv, path },
            refresh_agents_modal,
        })),
        PendingEditorRequest::PromptDraft {
            agent_id,
            original_text,
        } => match PromptEditorFile::create(&original_text) {
            Ok(file) => Ok(Some(PreparedEditorRequest::PromptDraft {
                launch: EditorLaunch {
                    argv,
                    path: file.path().to_path_buf(),
                },
                agent_id,
                original_text,
                file,
            })),
            Err(error) => {
                tracing::warn!(%error, "external prompt editor: temp-file creation failed");
                Err(PrepareError {
                    request: PendingEditorRequest::PromptDraft {
                        agent_id,
                        original_text,
                    },
                    message: PROMPT_EDITOR_PREPARE_FAILURE.to_owned(),
                })
            }
        },
    }
}

#[derive(Debug)]
pub(crate) struct PrepareError {
    request: PendingEditorRequest,
    message: String,
}

pub(crate) fn finish_prepare_error(app: &mut AppView, error: PrepareError) {
    tracing::warn!(error = %error.message, "external editor: could not prepare child");
    match error.request {
        PendingEditorRequest::PromptDraft { agent_id, .. } => {
            report_prompt_failure(app, agent_id, &error.message);
        }
        PendingEditorRequest::ConfigFile { .. } => report_config_failure(app, &error.message),
    }
}

fn report_config_failure(app: &mut AppView, message: &str) {
    if app.screen_mode.is_minimal()
        && let ActiveView::Agent(id) = app.active_view
        && let Some(agent) = app.agents.get_mut(&id)
    {
        let block = RenderBlock::system(message.to_owned());
        if let Some(child_sid) = agent.active_subagent.clone()
            && let Some(child) = agent.subagent_views.get_mut(&child_sid)
        {
            child.scrollback.push_block(block);
        } else {
            agent.scrollback.push_block(block);
        }
    } else {
        app.show_toast(message);
    }
}

pub(crate) fn finish(
    app: &mut AppView,
    prepared: PreparedEditorRequest,
    editor_result: Result<std::process::ExitStatus, std::io::Error>,
) {
    match prepared {
        PreparedEditorRequest::ConfigFile {
            refresh_agents_modal,
            ..
        } => {
            if let Err(error) = editor_result {
                tracing::warn!(%error, "configuration editor: child failed");
            }
            if let Some(tab) = refresh_agents_modal
                && let ActiveView::Agent(id) = app.active_view
                && let Some(agent) = app.agents.get_mut(&id)
                && let Some(ref mut modal) = agent.agents_modal
            {
                modal.refresh_after_editor(tab);
            }
        }
        PreparedEditorRequest::PromptDraft {
            agent_id,
            original_text,
            file,
            ..
        } => {
            let outcome = match editor_result {
                Ok(status) if status.success() => file.read(),
                Ok(_) => Err(PROMPT_EDITOR_NONZERO),
                Err(error) => {
                    tracing::warn!(%error, "external prompt editor: child failed");
                    Err(PROMPT_EDITOR_FAILURE)
                }
            };
            apply_prompt_outcome(app, agent_id, original_text, outcome);
        }
    }
}

fn apply_prompt_outcome(
    app: &mut AppView,
    agent_id: AgentId,
    original_text: String,
    outcome: Result<String, &'static str>,
) {
    if app
        .agents
        .get(&agent_id)
        .is_some_and(|agent| agent.prompt.text() != original_text)
    {
        tracing::warn!(
            agent_id = agent_id.0,
            "external prompt editor: draft changed while editor was open"
        );
        report_prompt_failure(app, agent_id, PROMPT_EDITOR_STALE);
        return;
    }
    match outcome {
        Ok(text) => apply_prompt_text(app, agent_id, text),
        Err(message) => report_prompt_failure(app, agent_id, message),
    }
}

/// Purpose: This function applies edited text without losing attachment ownership.
/// Input: The app, target agent and editor text.
/// Output: The updated draft, or the original draft when a marker is absent.
pub(crate) fn apply_prompt_text(app: &mut AppView, agent_id: AgentId, text: String) {
    let Some(agent) = app.agents.get_mut(&agent_id) else {
        return;
    };
    agent.prompt.history_search.deactivate();
    // Attachment files remain owned by the widget. The editor may move their
    // visible markers, but removal must not silently delete an attachment.
    let mut draft = agent.prompt.stash();
    let mut attachments: Vec<_> = draft
        .chip_elements
        .iter()
        .filter(|chip| {
            chip.kind == crate::views::prompt_widget::KIND_FILE_REF
                || chip.kind == crate::views::prompt_widget::KIND_IMAGE
        })
        .cloned()
        .collect();
    // A short marker must not claim the prefix of a longer attachment marker.
    attachments.sort_by_key(|chip| std::cmp::Reverse(chip.range.len()));
    let mut ranges = Vec::new();
    for chip in &mut attachments {
        let Some(label) = draft.text.get(chip.range.clone()) else {
            agent.prompt.restore(draft);
            report_prompt_failure(
                app,
                agent_id,
                "The attachment markers changed; the original draft was kept.",
            );
            return;
        };
        let Some((start, _)) = text.match_indices(label).find(|(start, _)| {
            let end = *start + label.len();
            ranges
                .iter()
                .all(|other: &std::ops::Range<usize>| other.end <= *start || end <= other.start)
        }) else {
            agent.prompt.restore(draft);
            report_prompt_failure(
                app,
                agent_id,
                "Keep the attachment markers in the editor; the original draft was kept.",
            );
            return;
        };
        let range = start..start + label.len();
        chip.range = range.clone();
        ranges.push(range);
    }
    // Pasted text is already materialized in the draft. Editor changes make it
    // ordinary text; only attachment markers need immutable chip ownership.
    attachments.sort_by_key(|chip| chip.range.start);
    draft.chip_elements = attachments;
    draft.text = text.clone();
    draft.cursor = text.len();
    agent.prompt.restore(draft);
    agent.prompt.clear_history();
    agent.prompt.set_cursor(text.len());
    agent.prompt.refresh_slash(&agent.session.models);
    agent.prompt.prompt_suggestion.clear();
}

pub(crate) fn report_prompt_failure(app: &mut AppView, agent_id: AgentId, message: &str) {
    if let Some(agent) = app.agents.get_mut(&agent_id) {
        agent
            .scrollback
            .push_block(RenderBlock::system(message.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn success_status() -> std::process::ExitStatus {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(0)
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(0)
        }
    }

    #[test]
    fn editor_resolution_and_parsing_follow_visual_editor_vi_order() {
        assert_eq!(
            resolve_editor_argv(Some("visual --wait"), Some("editor")).unwrap(),
            ["visual", "--wait"]
        );
        assert_eq!(
            resolve_editor_argv(Some("  "), Some("editor --name 'prompt draft'")).unwrap(),
            ["editor", "--name", "prompt draft"]
        );
        assert_eq!(resolve_editor_argv(None, None).unwrap(), ["vi"]);
        assert!(parse_editor_argv("editor 'unterminated").is_err());
        assert!(parse_editor_argv("   ").is_err());
    }

    #[test]
    fn prompt_file_preserves_text_rejects_bad_input_and_cleans_on_drop() {
        let file = PromptEditorFile::create("first\nsecond\n").unwrap();
        let path = file.path().to_path_buf();
        assert_eq!(file.read().unwrap(), "first\nsecond\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        drop(file);
        assert!(!path.exists());

        let file = PromptEditorFile::create("").unwrap();
        std::fs::write(file.path(), [0xff, 0xfe]).unwrap();
        assert_eq!(file.read(), Err(PROMPT_EDITOR_INVALID_UTF8));

        let file = PromptEditorFile::create("").unwrap();
        std::fs::File::options()
            .write(true)
            .open(file.path())
            .unwrap()
            .set_len(PROMPT_EDITOR_MAX_BYTES + 1)
            .unwrap();
        assert_eq!(file.read(), Err(PROMPT_EDITOR_TOO_LARGE));
    }

    #[test]
    fn editor_atomic_replace_preserves_the_returned_draft() {
        let file = PromptEditorFile::create("original").unwrap();
        let replacement = file.path().with_extension("replacement");
        std::fs::write(&replacement, "atomic replacement\n").unwrap();
        std::fs::rename(&replacement, file.path()).unwrap();
        assert_eq!(file.read().unwrap(), "atomic replacement\n");
        let (mut app, _) = app_with_prompt_request();
        apply_prompt_outcome(&mut app, AgentId(0), "original".to_owned(), file.read());
        assert_eq!(
            app.agents[&AgentId(0)].prompt.text(),
            "atomic replacement\n"
        );
    }

    #[test]
    fn prepared_prompt_file_cleans_up_when_never_spawned() {
        let file = PromptEditorFile::create("cancelled draft").expect("prepare prompt file");
        let prepared = PreparedEditorRequest::PromptDraft {
            launch: EditorLaunch {
                argv: vec!["editor".to_owned()],
                path: file.path().to_path_buf(),
            },
            agent_id: AgentId(9),
            original_text: "cancelled draft".to_owned(),
            file,
        };
        let path = prepared.launch().path.clone();
        assert!(path.exists());
        drop(prepared);
        assert!(!path.exists());
    }

    fn app_with_prompt_request() -> (AppView, PendingEditorRequest) {
        let id = AgentId(0);
        let mut app = crate::app::app_view::tests::test_app();
        let mut agent = crate::test_util::make_agent_view(Some("session"), "/work");
        agent.session.id = id;
        agent.prompt.set_text("original");
        app.agents.insert(id, agent);
        app.active_view = ActiveView::Agent(id);
        app.screen_mode = crate::app::ScreenMode::Minimal;
        (
            app,
            PendingEditorRequest::PromptDraft {
                agent_id: id,
                original_text: "original".to_owned(),
            },
        )
    }

    #[test]
    fn config_prepare_error_is_visible_in_fullscreen_and_minimal() {
        let id = AgentId(0);
        let mut app = crate::app::app_view::tests::test_app();
        app.agents.insert(
            id,
            crate::test_util::make_agent_view(Some("session"), "/work"),
        );
        app.active_view = ActiveView::Agent(id);
        let message = "could not parse $VISUAL or $EDITOR";
        let error = || PrepareError {
            request: PendingEditorRequest::ConfigFile {
                path: PathBuf::from("/tmp/agent-config.md"),
                refresh_agents_modal: None,
            },
            message: message.to_owned(),
        };

        app.screen_mode = crate::app::ScreenMode::Fullscreen;
        finish_prepare_error(&mut app, error());
        assert_eq!(
            app.agents[&id]
                .toast
                .as_ref()
                .map(|(text, _)| text.as_str()),
            Some(message)
        );

        app.agents.get_mut(&id).unwrap().toast = None;
        app.screen_mode = crate::app::ScreenMode::Minimal;
        finish_prepare_error(&mut app, error());
        assert!(
            app.agents[&id]
                .scrollback
                .iter_entries()
                .any(|(_, entry)| entry.block.searchable_text().as_deref() == Some(message))
        );
    }

    #[test]
    fn revalidation_cancels_after_warm_voice_ownership_change() {
        let (mut app, request) = app_with_prompt_request();
        let id = AgentId(0);
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        app.voice_cmd_tx = Some(tx);
        app.voice_state = crate::app::app_view::VoiceState::Recording {
            hold: false,
            target: crate::app::app_view::VoiceTarget::Agent(id),
            interim: None,
        };
        assert!(prepare(&mut app, request).unwrap().is_none());
        assert!(
            app.agents[&id]
                .scrollback
                .iter_entries()
                .any(|(_, entry)| entry.block.searchable_text().as_deref() == Some(VOICE_MESSAGE))
        );
    }

    #[test]
    fn revalidation_cancels_after_cold_voice_ownership_change() {
        let (mut app, request) = app_with_prompt_request();
        let id = AgentId(0);
        app.voice_state = crate::app::app_view::VoiceState::ColdStart {
            hold: false,
            target: crate::app::app_view::VoiceTarget::Agent(id),
        };
        assert!(prepare(&mut app, request).unwrap().is_none());
        assert!(
            app.agents[&id]
                .scrollback
                .iter_entries()
                .any(|(_, entry)| entry.block.searchable_text().as_deref() == Some(VOICE_MESSAGE))
        );
    }

    #[test]
    fn revalidation_cancels_after_paste_probe_ownership_change() {
        let (mut app, request) = app_with_prompt_request();
        let id = AgentId(0);
        app.agents.get_mut(&id).unwrap().paste_probe_in_flight = 1;
        assert!(prepare(&mut app, request).unwrap().is_none());
        assert!(
            app.agents[&id]
                .scrollback
                .iter_entries()
                .any(|(_, entry)| entry.block.searchable_text().as_deref() == Some(PASTE_MESSAGE))
        );
    }

    #[test]
    fn elicitation_keeps_composer_ownership_during_editor_requests() {
        for mode in [
            crate::app::ScreenMode::Minimal,
            crate::app::ScreenMode::Fullscreen,
        ] {
            let (mut app, request) = app_with_prompt_request();
            app.screen_mode = mode;
            let elicitation = serde_json::from_value(serde_json::json!({
                "sessionId": "session", "toolCallId": "editor-guard", "serverName": "fixture",
                "message": "Required input", "mode": "form", "requestedSchema": {
                    "type": "object", "properties": {}
                }
            }))
            .unwrap();
            app.agents.get_mut(&AgentId(0)).unwrap().elicitation_view = Some(
                crate::views::elicitation_view::ElicitationViewState::from_request(
                    elicitation,
                    None,
                    None,
                ),
            );
            assert!(prepare(&mut app, request).unwrap().is_none());
            assert!(app.agents[&AgentId(0)].elicitation_view.is_some());
            assert_eq!(app.agents[&AgentId(0)].prompt.text(), "original");
        }
    }

    #[test]
    fn finish_success_failure_and_stale_paths_preserve_contracts() {
        let id = AgentId(0);
        let mut app = crate::app::app_view::tests::test_app();
        let mut agent = crate::test_util::make_agent_view(Some("session"), "/work");
        agent.session.id = id;
        agent.prompt.set_text("original");
        app.agents.insert(id, agent);
        app.active_view = ActiveView::Agent(id);

        let file = PromptEditorFile::create("edited\n").unwrap();
        let prepared = PreparedEditorRequest::PromptDraft {
            launch: EditorLaunch {
                argv: vec!["editor".to_owned()],
                path: file.path().to_path_buf(),
            },
            agent_id: id,
            original_text: "original".to_owned(),
            file,
        };
        finish(&mut app, prepared, Ok(success_status()));
        assert_eq!(app.agents[&id].prompt.text(), "edited\n");

        app.agents.get_mut(&id).unwrap().prompt.set_text("newer");
        apply_prompt_outcome(&mut app, id, "original".to_owned(), Ok("stale".to_owned()));
        assert_eq!(app.agents[&id].prompt.text(), "newer");

        apply_prompt_outcome(&mut app, id, "newer".to_owned(), Err(PROMPT_EDITOR_NONZERO));
        assert_eq!(app.agents[&id].prompt.text(), "newer");
        assert!(
            app.agents[&id]
                .scrollback
                .iter_entries()
                .any(|(_, entry)| entry.block.searchable_text().as_deref()
                    == Some(PROMPT_EDITOR_NONZERO))
        );
    }

    #[test]
    fn editor_moves_attachment_markers_and_keeps_files_when_a_marker_is_removed() {
        let mut app = crate::app::app_view::tests::test_app();
        let id = AgentId(0);
        let mut agent = crate::test_util::make_agent_view(Some("session"), "/work");
        agent.session.id = id;
        agent.prompt.textarea.insert_element(
            "@src/main.rs",
            crate::views::prompt_widget::KIND_FILE_REF,
            None,
        );
        app.agents.insert(id, agent);
        app.active_view = ActiveView::Agent(id);
        apply_prompt_text(&mut app, id, "explain @src/main.rs please".to_owned());
        assert_eq!(app.agents[&id].prompt.textarea.elements()[0].range, 8..20);
        assert_eq!(app.agents[&id].prompt.text(), "explain @src/main.rs please");
        apply_prompt_text(&mut app, id, "marker removed".to_owned());
        assert_eq!(app.agents[&id].prompt.text(), "explain @src/main.rs please");
        assert_eq!(app.agents[&id].prompt.textarea.elements().len(), 1);
    }

    /// Purpose: Verify separate occurrences retain duplicate attachment chips.
    /// Input: Two identical file references and edited text with two markers.
    /// Output: Distinct ranges persist; a missing duplicate keeps the original draft.
    #[test]
    fn editor_preserves_repeated_attachment_markers_at_distinct_positions() {
        let mut app = crate::app::app_view::tests::test_app();
        let id = AgentId(0);
        let mut agent = crate::test_util::make_agent_view(Some("session"), "/work");
        agent.session.id = id;
        for index in 0..2 {
            if index > 0 {
                agent.prompt.textarea.insert_str(" and ");
            }
            agent.prompt.textarea.insert_element(
                "@src/main.rs",
                crate::views::prompt_widget::KIND_FILE_REF,
                None,
            );
        }
        app.agents.insert(id, agent);
        app.active_view = ActiveView::Agent(id);
        let edited = "compare @src/main.rs with @src/main.rs please";
        apply_prompt_text(&mut app, id, edited.to_owned());
        let prompt = &app.agents[&id].prompt;
        assert_eq!(prompt.text(), edited);
        let ranges = prompt
            .textarea
            .elements()
            .iter()
            .map(|chip| chip.range.clone())
            .collect::<Vec<_>>();
        assert_eq!(ranges, vec![8..20, 26..38]);
        apply_prompt_text(&mut app, id, "only @src/main.rs remains".into());
        assert_eq!(app.agents[&id].prompt.text(), edited);
        assert_eq!(app.agents[&id].prompt.textarea.elements().len(), 2);
    }

    /// Purpose: Assign whole attachment markers before any shorter marker can claim their prefixes.
    /// Input: Reordered file chips with shared prefixes, an edited paste and an owned image.
    /// Output: Every marker retains its range and owner; a missing marker keeps the prior draft.
    #[test]
    fn editor_matches_longer_attachment_markers_before_prefixes() {
        use crate::views::prompt_widget::{KIND_FILE_REF, KIND_IMAGE, KIND_PASTE};
        let short = "@src/main.rs";
        let long = "@src/main.rs.bak";
        for original_order in [[short, long], [long, short]] {
            let (mut app, _) = app_with_prompt_request();
            let id = AgentId(0);
            let staged =
                std::env::temp_dir().join(format!("editor-prefix-image-{}", uuid::Uuid::new_v4()));
            std::fs::write(&staged, b"fixture").unwrap();
            let agent = app.agents.get_mut(&id).unwrap();
            agent.prompt.set_text("");
            agent.prompt.handle_paste("first\nsecond\nthird\nfourth");
            assert!(
                agent
                    .prompt
                    .textarea
                    .elements()
                    .iter()
                    .any(|chip| chip.kind == KIND_PASTE)
            );
            for label in original_order {
                agent.prompt.textarea.insert_str(" ");
                agent
                    .prompt
                    .textarea
                    .insert_element(label, KIND_FILE_REF, None);
            }
            let mut image = super::super::agent_view::test_fixtures::test_pasted_image();
            image.dimensions = Some((8, 8));
            image.staged_temp_path = Some(staged.clone());
            agent.prompt.insert_image(image).unwrap();
            let original = agent.prompt.text().to_owned();
            let edited = format!(
                "first\nrevised second\nthird\nfourth\ncompare {long} with {short} please [Image #1]"
            );
            let file = PromptEditorFile::create(&original).unwrap();
            std::fs::write(file.path(), &edited).unwrap();
            finish(
                &mut app,
                PreparedEditorRequest::PromptDraft {
                    launch: EditorLaunch {
                        argv: vec!["editor".into()],
                        path: file.path().to_path_buf(),
                    },
                    agent_id: id,
                    original_text: original,
                    file,
                },
                Ok(success_status()),
            );
            let agent = &app.agents[&id];
            assert_eq!(agent.prompt.text(), edited);
            let chips = agent.prompt.textarea.elements();
            assert_eq!(chips.len(), 3);
            let files: Vec<_> = chips
                .iter()
                .filter(|chip| chip.kind == KIND_FILE_REF)
                .map(|chip| &edited[chip.range.clone()])
                .collect();
            assert_eq!(files, vec![long, short]);
            assert!(chips.iter().any(|chip| chip.kind == KIND_IMAGE));
            assert!(chips.iter().all(|chip| chip.kind != KIND_PASTE));
            assert!(
                chips
                    .windows(2)
                    .all(|pair| pair[0].range.end <= pair[1].range.start)
            );
            assert_eq!(agent.prompt.images.len(), 1);
            assert_eq!(
                agent.prompt.images[0].staged_temp_path.as_ref(),
                Some(&staged)
            );
            assert!(staged.exists());
            apply_prompt_text(&mut app, id, edited.replace(long, "removed"));
            assert_eq!(app.agents[&id].prompt.text(), edited);
            assert_eq!(app.agents[&id].prompt.textarea.elements().len(), 3);
            assert_eq!(app.agents[&id].prompt.images.len(), 1);
            assert!(staged.exists());
            app.agents.get_mut(&id).unwrap().prompt.set_text("");
            assert!(!staged.exists());
        }
    }

    /// Purpose: Permit edits inside real paste chips while keeping file and image attachments.
    /// Input: A fullscreen four-line paste or a compact two-line paste, plus attachment markers.
    /// Output: Failed marker edits restore every chip; successful edits retain attachment ownership.
    #[test]
    fn editor_edits_paste_chips_and_retains_attachment_ownership() {
        use crate::views::prompt_widget::{KIND_FILE_REF, KIND_IMAGE, KIND_PASTE};
        for (compact, paste) in [
            (false, "first\nsecond\nthird\nfourth"),
            (true, "first\nsecond"),
        ] {
            let (mut app, _) = app_with_prompt_request();
            let id = AgentId(0);
            let staged =
                std::env::temp_dir().join(format!("editor-image-{}", uuid::Uuid::new_v4()));
            std::fs::write(&staged, b"fixture").unwrap();
            let agent = app.agents.get_mut(&id).unwrap();
            agent.prompt.set_text("");
            agent.prompt.set_compact(compact);
            agent.prompt.handle_paste(paste);
            assert!(
                agent
                    .prompt
                    .textarea
                    .elements()
                    .iter()
                    .any(|chip| chip.kind == KIND_PASTE)
            );
            agent.prompt.textarea.insert_str(" ");
            agent
                .prompt
                .textarea
                .insert_element("@src/main.rs", KIND_FILE_REF, None);
            agent.prompt.textarea.insert_str(" ");
            let mut image = super::super::agent_view::test_fixtures::test_pasted_image();
            image.dimensions = Some((8, 8));
            image.staged_temp_path = Some(staged.clone());
            agent.prompt.insert_image(image).unwrap();
            let original = agent.prompt.text().to_owned();
            // A removed image marker must keep the original paste chip as well.
            apply_prompt_text(
                &mut app,
                id,
                format!("{} @src/main.rs", paste.replace("second", "edited")),
            );
            let agent = &app.agents[&id];
            assert_eq!(agent.prompt.text(), original);
            assert_eq!(agent.prompt.textarea.elements().len(), 3);
            assert!(
                agent
                    .prompt
                    .textarea
                    .elements()
                    .iter()
                    .any(|chip| chip.kind == KIND_PASTE)
            );
            assert!(staged.exists());
            let edited = format!(
                "editor introduction\n{}",
                original.replace("second", "revised second line")
            );
            let file = PromptEditorFile::create(&original).unwrap();
            std::fs::write(file.path(), &edited).unwrap();
            let prepared = PreparedEditorRequest::PromptDraft {
                launch: EditorLaunch {
                    argv: vec!["editor".to_owned()],
                    path: file.path().to_path_buf(),
                },
                agent_id: id,
                original_text: original,
                file,
            };
            finish(&mut app, prepared, Ok(success_status()));
            let agent = &app.agents[&id];
            assert_eq!(agent.prompt.text(), edited);
            let chips = agent.prompt.textarea.elements();
            assert_eq!(chips.len(), 2);
            assert!(chips.iter().any(|chip| chip.kind == KIND_FILE_REF));
            assert!(chips.iter().any(|chip| chip.kind == KIND_IMAGE));
            assert!(chips.iter().all(|chip| chip.kind != KIND_PASTE));
            for chip in chips {
                let label = &edited[chip.range.clone()];
                assert!(label == "@src/main.rs" || label.starts_with("[Image #"));
            }
            assert_eq!(agent.prompt.images.len(), 1);
            assert_eq!(
                agent.prompt.images[0].staged_temp_path.as_ref(),
                Some(&staged)
            );
            assert!(staged.exists());
            app.agents.get_mut(&id).unwrap().prompt.set_text("");
            assert!(
                !staged.exists(),
                "the widget retains ownership until the draft is cleared"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn editor_special_files_are_refused_without_blocking_or_replacing_the_draft() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::symlink;
        use std::os::unix::net::UnixListener;
        for kind in ["fifo", "socket", "symlink"] {
            let file = PromptEditorFile::create("original").unwrap();
            std::fs::remove_file(file.path()).unwrap();
            let target =
                std::env::temp_dir().join(format!("editor-target-{}", uuid::Uuid::new_v4()));
            let mut listener = None;
            match kind {
                "fifo" => {
                    let path = std::ffi::CString::new(file.path().as_os_str().as_bytes()).unwrap();
                    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
                }
                "socket" => listener = Some(UnixListener::bind(file.path()).unwrap()),
                "symlink" => {
                    std::fs::write(&target, "replacement").unwrap();
                    symlink(&target, file.path()).unwrap();
                }
                _ => unreachable!(),
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                let _ = tx.send(file.read());
            });
            let result = rx
                .recv_timeout(std::time::Duration::from_secs(1))
                .expect("special file read must remain bounded");
            worker.join().unwrap();
            assert!(result.is_err(), "{kind} must not become an editor draft");
            let (mut app, _) = app_with_prompt_request();
            apply_prompt_outcome(&mut app, AgentId(0), "original".to_owned(), result);
            assert_eq!(app.agents[&AgentId(0)].prompt.text(), "original");
            drop(listener);
            if target.exists() {
                std::fs::remove_file(target).unwrap();
            }
        }
    }

    #[test]
    fn unconsumed_prompt_request_has_no_materialized_path() {
        let request = PendingEditorRequest::PromptDraft {
            agent_id: AgentId(7),
            original_text: "sensitive draft".to_owned(),
        };
        assert!(matches!(
            request,
            PendingEditorRequest::PromptDraft {
                agent_id: AgentId(7),
                ref original_text,
            } if original_text == "sensitive draft"
        ));
        drop(request);
    }
}
