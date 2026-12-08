//! Purpose: Switch screen modes while the same session, drafts, and requests stay live.
//! Input: A target mode and the current terminal ownership.
//! Output: A reseeded UI or a bounded failure with safe terminal teardown.
//! Adapted from xai-org/grok-build 2bdd1d6 (Apache-2.0).

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::event;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};

use super::{PagerTerminal, ScreenMode};
use crate::app::agent_view::AgentView;
use crate::app::app_view::AppView;

// Resolve the regular theme at most once: re-resolving on a later round-trip would clobber an in-session /theme choice held in the cache
static THEME_RESOLVED_FOR_FULL_TUI: AtomicBool = AtomicBool::new(false);

pub(super) fn mark_theme_resolved() {
    THEME_RESOLVED_FOR_FULL_TUI.store(true, Ordering::Release);
}

/// Purpose: Pause full-screen input owners without dropping user drafts.
/// Input: Browser, search, and transcript editor state from one session.
/// Output: State that the full-screen mode can restore after supported cards close.
pub(crate) struct SuspendedSurfaces {
    session_id: Option<agent_client_protocol::SessionId>,
    pane: crate::app::agent_view::AgentPane,
    pub(crate) hub: Option<crate::views::hub_browser::HubBrowserState>,
    search: Option<crate::scrollback::ScrollbackSearchState>,
    inline_edit: Option<crate::app::inline_edit::InlineEditState>,
    files: Option<(bool, bool)>,
    pull_request: Option<(crate::views::pull_request::summary::Display, bool)>,
    workflows: bool,
}

/// A manual plan comment borrows the main composer and has no minimal host.
/// Keep that draft in place until the user leaves its transcript editor.
pub(crate) fn switch_refusal(app: &AppView) -> Option<&'static str> {
    app.agents
        .values()
        .any(has_borrowed_composer)
        .then_some("Finish the current plan comment before switching modes. The draft was kept.")
}

fn has_borrowed_composer(agent: &AgentView) -> bool {
    agent.casual_commenting_range.is_some()
        || agent
            .subagent_views
            .values()
            .any(|child| has_borrowed_composer(child))
}

fn suspend_surfaces(agent: &mut AgentView) {
    if agent.suspended_for_minimal.is_some() {
        return;
    }
    let files = agent.file_browser.as_mut().map(|browser| {
        let state = (browser.visible, browser.focused);
        browser.visible = false;
        browser.focused = false;
        browser.clear_pointer();
        state
    });
    let pull_request = agent.pull_request.as_mut().map(|viewer| {
        let state = (viewer.summary.display, viewer.column_focused);
        viewer.summary.display = crate::views::pull_request::summary::Display::Closed;
        viewer.column_focused = false;
        viewer.summary.clear_hits();
        state
    });
    agent.dismiss_jump_picker();
    let inline_edit = agent.inline_edit.take();
    if inline_edit.is_some() {
        agent.scrollback.set_inline_edit_height(None);
    }
    agent.suspended_for_minimal = Some(SuspendedSurfaces {
        session_id: agent.session.session_id.clone(),
        pane: agent.active_pane,
        hub: agent.hub_browser.take(),
        search: agent.scrollback_search.take(),
        inline_edit,
        files,
        pull_request,
        workflows: std::mem::take(&mut agent.show_workflows),
    });
    agent.active_pane = crate::app::agent_view::AgentPane::Prompt;
}

/// Restore paused views only after a supported modal releases its input.
pub(crate) fn restore_suspended_surfaces(app: &mut AppView) {
    if app.screen_mode.is_minimal() {
        return;
    }
    for agent in app.agents.values_mut() {
        restore_agent_surfaces(agent);
    }
}

fn restore_agent_surfaces(agent: &mut AgentView) {
    restore_agent_surface(agent);
    for child in agent.subagent_views.values_mut() {
        restore_agent_surfaces(child);
    }
}

fn restore_agent_surface(agent: &mut AgentView) {
    if !agent.no_input_overlay_pending()
        || agent.active_modal.is_some()
        || agent.extensions_modal.is_some()
    {
        return;
    }
    let Some(saved) = agent.suspended_for_minimal.take() else {
        return;
    };
    if saved.session_id != agent.session.session_id {
        return;
    }
    agent.active_pane = saved.pane;
    if agent.hub_browser.is_none() {
        agent.hub_browser = saved.hub;
    }
    if agent.scrollback_search.is_none() {
        agent.scrollback_search = saved.search;
    }
    if agent.inline_edit.is_none() {
        agent.inline_edit = saved.inline_edit;
    }
    if let Some((visible, focused)) = saved.files
        && let Some(browser) = &mut agent.file_browser
    {
        browser.visible = visible;
        browser.focused = focused;
    }
    if let Some((display, focused)) = saved.pull_request
        && let Some(viewer) = &mut agent.pull_request
    {
        viewer.summary.display = display;
        viewer.column_focused = focused;
    }
    agent.show_workflows = saved.workflows;
}

/// Re-seed every mode-derived piece of app state (pure state, no terminal escapes); keep in lockstep with the startup seeding sites.
pub(crate) fn reseed_screen_mode(app: &mut AppView, mode: ScreenMode) {
    super::apply_screen_mode_globals(mode);

    if !mode.is_minimal() && !THEME_RESOLVED_FOR_FULL_TUI.swap(true, Ordering::AcqRel) {
        let late_theme = crate::theme::cache::resolve_initial_theme_no_osc11();
        crate::theme::cache::set(late_theme);
        tracing::info!(?late_theme, "mode switch: resolved regular theme");
    }

    app.screen_mode = mode;
    app.cursor = crate::render::draw::CursorState::new();
    app.registry = crate::actions::ActionRegistry::defaults_with_config_for(
        mode,
        super::mouse_reporting_toggle_enabled(),
    );
    app.welcome_prompt.set_screen_mode(mode);
    // Minimal turns mouse capture off; without a motion event the last hover would stick.
    app.last_mouse_pos = None;
    for agent in app.agents.values_mut() {
        reseed_agent_screen_mode(agent, mode);
    }
}

fn reseed_agent_screen_mode(agent: &mut AgentView, mode: ScreenMode) {
    if mode.is_minimal() {
        suspend_surfaces(agent);
        agent.scrollback.suspend_fullscreen_fold_policy();
    }
    agent.prompt.set_screen_mode(mode);
    clear_mode_hover(agent);
    if !mode.is_minimal() {
        restore_agent_surface(agent);
        agent.scrollback.restore_fullscreen_fold_policy();
    }
    for child in agent.subagent_views.values_mut() {
        reseed_agent_screen_mode(child, mode);
    }
}

/// Purpose: Clear stale pointer state without a platform modifier query.
/// Input: An agent whose screen coordinates will change.
/// Output: No hover or drag state from the previous screen mode.
fn clear_mode_hover(agent: &mut AgentView) {
    agent.last_mouse_pos = (u16::MAX, u16::MAX);
    agent.last_mouse_moved_at = None;
    agent.pending_text_drag = None;
    agent.drag_selection = None;
    agent.pending_block_drag = None;
    agent.block_drag_selection = None;
    agent.deferred_text_press = None;
    agent.last_drag_mouse = None;
    agent.drag_autoscroll = None;
    agent.left_mouse_down = false;
    agent.plan_prompt_mouse_drag = false;
    agent.pending_scrollback_click = None;
    agent.pending_link_click = None;
    agent.last_click = None;
    agent.last_text_click = None;
    agent.scrollbar_dragging = false;
    agent.question_scrollbar_dragging = false;
    agent.hovered_entry = None;
    agent.hovered_prompt = false;
    agent.hovered_link_idx = None;
    agent.timeline_hover = None;
    agent.timeline_hover_preview = None;
    agent.hovered_follow_up_chip = None;
    agent.hovered_question_item = None;
    agent.hovered_question_button = None;
    agent.hovered_permission_item = None;
    agent.modal_hovered_key = None;
    agent.surface_hint_hover = None;
    agent.tasks.hovered_kill = None;
    agent.tasks.hovered_view = None;
    agent.queue.clear_delete_hover();
    agent.queue.clear_send_now_hover();
    agent.queue.clear_edit_hover();
    agent.queue.clear_row_hover();
    agent.prompt.history_search.set_hovered(None);
    agent.prompt.file_search.set_hovered(None);
    agent.prompt.set_slash_hovered(None);
    agent.prompt.set_completion_hovered(None);
    for hit in [
        &mut agent.hit_badge,
        &mut agent.hit_context,
        &mut agent.hit_credits,
        &mut agent.hit_todo_close,
        &mut agent.hit_queue_close,
        &mut agent.hit_queue_badge,
        &mut agent.hit_plan_button,
        &mut agent.hit_plan_approval_status,
        &mut agent.hit_follow_indicator,
        &mut agent.hit_response_top_indicator,
        &mut agent.hit_cancel_button,
        &mut agent.hit_bg_button,
        &mut agent.hit_watching_cue,
        &mut agent.hit_announcement_hide,
        &mut agent.hit_announcement_cta,
        &mut agent.privacy_banner.hit_opt_in,
        &mut agent.privacy_banner.hit_opt_out,
        &mut agent.privacy_banner.hit_terms,
        &mut agent.privacy_banner.hit_policy,
        &mut agent.plugin_cta.hit_connect,
        &mut agent.plugin_cta.hit_dismiss,
        &mut agent.hit_voice_stop_button,
        &mut agent.hit_bg_status,
        &mut agent.hit_goal_status,
        &mut agent.hit_bg_close,
        &mut agent.hit_catalog_close,
        &mut agent.hit_cwd,
        &mut agent.hit_n_shot_label,
        &mut agent.hit_hub_label,
        &mut agent.hit_upgrade_cta,
        &mut agent.hit_sb_copy,
        &mut agent.hit_sb_view,
    ] {
        hit.hovered = false;
    }
}

/// Result of [`transition_terminal`].
#[derive(Debug)]
pub(crate) enum ModeSwitchOutcome {
    /// The terminal is live in the target mode; the caller must reseed and fully repaint.
    Switched,
    /// Rolled back; the terminal stays in the previous mode and app state is untouched.
    Aborted(String),
    /// Terminal state is unknown; the caller must fall back to the exec relaunch.
    NeedsExecFallback(String),
}

pub(crate) struct TransitionSettings {
    pub minimal_live_rows: u16,
    pub capture_mouse: bool,
}

/// Purpose: Change the terminal with bounded ownership and writer barriers.
/// Input: The source and target modes, viewport size, and reader park flags.
/// Output: A switched terminal, an unchanged terminal, or a required safe exit.
/// Note: This function does not consume queued user input or issue a cursor query.
pub(crate) fn transition_terminal(
    terminal: &mut PagerTerminal,
    from: ScreenMode,
    to: ScreenMode,
    settings: TransitionSettings,
    input_paused: &AtomicBool,
    reader_parked: &AtomicBool,
) -> ModeSwitchOutcome {
    if to == ScreenMode::Inline {
        return ModeSwitchOutcome::Aborted("inline is not a switch target".into());
    }
    if !super::event_loop::park_input_reader(
        input_paused,
        reader_parked,
        Duration::from_millis(500),
    ) {
        input_paused.store(false, Ordering::Release);
        return ModeSwitchOutcome::Aborted(
            "terminal input reader did not park before the mode switch".into(),
        );
    }
    let sync = terminal.backend_mut().writer_mut().writer_sync().clone();
    let before = wait_for_writer(&sync);
    let result = match before {
        Err(reason) => ModeSwitchOutcome::Aborted(reason),
        Ok(()) => match perform_screen_transition(terminal, from, to, settings) {
            Ok(()) => match wait_for_writer(&sync) {
                Ok(()) => {
                    super::set_current_screen_mode(to);
                    ModeSwitchOutcome::Switched
                }
                Err(reason) => ModeSwitchOutcome::NeedsExecFallback(reason),
            },
            Err(error) => ModeSwitchOutcome::NeedsExecFallback(error.to_string()),
        },
    };
    input_paused.store(false, Ordering::Release);
    result
}

fn wait_for_writer(sync: &crate::render::draw::WriterSync) -> Result<(), String> {
    match sync.wait_drained(Duration::from_millis(750)) {
        Ok(crate::render::draw::WriterDrain::Drained) => Ok(()),
        Ok(crate::render::draw::WriterDrain::TimedOut) => {
            Err("terminal writer did not drain before the mode switch".into())
        }
        Err(error) => Err(format!("terminal writer failed: {error}")),
    }
}

/// Purpose: Queue the screen change without a synchronous stdout write or cursor probe.
/// Input: The live terminal, target mode, and capture preference.
/// Output: Fresh viewport buffers. The existing backend and native history remain live.
fn perform_screen_transition(
    terminal: &mut PagerTerminal,
    from: ScreenMode,
    to: ScreenMode,
    settings: TransitionSettings,
) -> std::io::Result<()> {
    let (_, rows) = crossterm::terminal::size()?;
    let mut commands = Vec::new();
    match to {
        ScreenMode::Minimal => {
            crossterm::queue!(commands, event::DisableMouseCapture)?;
            if crate::terminal::terminal_context().mouse_reporting_leaks_as_raw_text() {
                commands.extend_from_slice(xai_crash_handler::terminal::MOUSE_TRACKING_RESET);
            }
            if from.is_fullscreen() {
                crossterm::queue!(commands, LeaveAlternateScreen)?;
            } else {
                terminal.clear()?;
                terminal.backend_mut().writer_mut().flush()?;
            }
            // Anchor at a known position. Newlines preserve the previous main-screen rows in native scrollback.
            crossterm::queue!(
                commands,
                crossterm::cursor::MoveTo(0, rows.saturating_sub(1))
            )?;
            terminal
                .backend_mut()
                .writer_mut()
                .escape_writer()
                .emit(commands)?;
            let height = settings
                .minimal_live_rows
                .clamp(3, rows.saturating_sub(1).max(3));
            terminal.set_viewport_at(
                ratatui::Viewport::Inline(height),
                ratatui::layout::Position::new(0, rows.saturating_sub(1)),
            )?;
            super::MOUSE_CAPTURE_ENABLED.store(false, Ordering::Release);
            #[cfg(windows)]
            super::win_native_selection::enable_native_selection();
        }
        ScreenMode::Fullscreen => {
            // Remove only the live inline region; committed native history is outside it.
            if !from.is_fullscreen() {
                terminal.clear()?;
                terminal.backend_mut().writer_mut().flush()?;
            }
            crossterm::queue!(commands, EnterAlternateScreen)?;
            if settings.capture_mouse {
                crossterm::queue!(commands, event::EnableMouseCapture)?;
            }
            terminal
                .backend_mut()
                .writer_mut()
                .escape_writer()
                .emit(commands)?;
            // Until all queued escapes drain, teardown must be prepared to leave an alternate screen.
            super::set_current_screen_mode(ScreenMode::Fullscreen);
            super::MOUSE_CAPTURE_ENABLED.store(settings.capture_mouse, Ordering::Release);
            terminal.set_viewport_at(
                ratatui::Viewport::Fullscreen,
                ratatui::layout::Position::ORIGIN,
            )?;
        }
        ScreenMode::Inline => {
            unreachable!("inline switch targets are rejected before terminal mutation")
        }
    }
    terminal.backend_mut().writer_mut().flush()?;
    Ok(())
}

/// Append `block` without landing after a live agent stream.
/// A non-thinking entry behind a streaming message makes minimal treat the stream as closed (`commit.rs::agent_message_stream_closed`).
/// The partial reply then commits early and freezes.
pub(crate) fn push_block_behind_live_stream(
    sb: &mut crate::scrollback::state::ScrollbackState,
    block: crate::scrollback::block::RenderBlock,
) {
    let anchor = (0..sb.len()).find_map(|i| {
        sb.entry(i)
            .and_then(|e| (e.is_running && !sb.is_committed(e.id)).then_some(e.id))
    });
    match anchor {
        Some(id) => {
            sb.insert_block_before(id, block);
        }
        None => {
            sb.push_block(block);
        }
    }
}

/// Close user-opened overlays minimal never paints (they would keep owning input while invisible); agent-initiated prompts are left alone.
pub(crate) fn dismiss_fullscreen_only_surfaces(app: &mut AppView) {
    for agent in app.agents.values_mut() {
        dismiss_agent_surfaces(agent);
    }
}

fn dismiss_agent_surfaces(agent: &mut AgentView) {
    if agent.gboom.take().is_some() {
        // Pop the game's kitty layer or later keys carry unexpected release events.
        super::pop_gboom_keyboard_flags();
    }
    agent.image_viewer = None;
    agent.video_viewer = None;
    if agent.plan_approval_view.is_none() {
        agent.line_viewer = None;
    }
    agent.block_viewer = None;
    agent.persona_detail = None;
    agent.agents_modal = None;
    agent.show_goal_detail = false;
    for child in agent.subagent_views.values_mut() {
        dismiss_agent_surfaces(child);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scrollback::block::RenderBlock;
    use crate::scrollback::types::DisplayMode;

    #[test]
    fn mode_requests_keep_the_live_session_and_do_not_quit() {
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let active = app.active_view;
        let session = app.active_session_id().map(str::to_owned);
        let effects = crate::app::dispatch::dispatch(
            crate::app::actions::Action::RelaunchInScreenMode { minimal: true },
            &mut app,
        );
        assert!(effects.is_empty());
        assert!(app.relaunch.is_none());
        assert_eq!(app.pending_screen_mode_switch, Some(ScreenMode::Minimal));
        assert_eq!(app.active_view, active);
        assert_eq!(app.active_session_id(), session.as_deref());
    }

    #[test]
    fn mode_round_trip_keeps_the_draft_session_and_thinking_choices() {
        let _guard = crate::theme::cache::pin_theme();
        mark_theme_resolved();
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let active = app.active_view;
        let session = app.active_session_id().map(str::to_owned);
        let agent_id = *app.agents.keys().next().unwrap();
        let agent = app.agents.get_mut(&agent_id).unwrap();
        agent.prompt.set_text("kept draft 日本語");
        let mut image = super::super::agent_view::test_fixtures::test_pasted_image();
        image.dimensions = Some((8, 8));
        agent.prompt.insert_image(image).unwrap();
        let draft = agent.prompt.text().to_owned();
        let mut appearance = crate::appearance::AppearanceConfig::default();
        appearance.scrollback.scroll.respect_manual_folds = true;
        agent.scrollback.set_appearance(appearance);
        let pinned = agent
            .scrollback
            .push_block(RenderBlock::thinking("manual choice"));
        let manual = agent.scrollback.get_by_id_mut(pinned).unwrap();
        manual.set_display_mode(DisplayMode::Expanded);
        manual.display_mode_pinned = true;
        let thought = agent
            .scrollback
            .push_block(RenderBlock::thinking("kept reasoning"));
        agent
            .scrollback
            .get_by_id_mut(thought)
            .unwrap()
            .set_display_mode(DisplayMode::Expanded);
        agent.hovered_entry = Some(0);
        agent.hovered_prompt = true;
        agent.left_mouse_down = true;
        agent.deferred_text_press = Some((2, 3));
        agent.hit_context.hovered = true;
        for mode in [
            ScreenMode::Minimal,
            ScreenMode::Fullscreen,
            ScreenMode::Minimal,
        ] {
            reseed_screen_mode(&mut app, mode);
            if mode.is_minimal() {
                // The minimal commit pass stamps even pinned entries as collapsed.
                app.agents
                    .get_mut(&agent_id)
                    .unwrap()
                    .scrollback
                    .get_by_id_mut(pinned)
                    .unwrap()
                    .set_display_mode(DisplayMode::Collapsed);
            } else {
                assert_eq!(
                    app.agents[&agent_id]
                        .scrollback
                        .get_by_id(pinned)
                        .unwrap()
                        .display_mode(),
                    DisplayMode::Expanded
                );
            }
            assert_eq!(app.screen_mode, mode);
            assert_eq!(crate::app::current_screen_mode(), mode);
            assert_eq!(crate::app::minimal_mode_active(), mode.is_minimal());
            assert_eq!(crate::views::modal_window::embedded(), mode.is_minimal());
            assert_eq!(
                crate::theme::cache::terminal_native_locked(),
                mode.is_minimal()
            );
            assert_eq!(app.active_view, active);
            assert_eq!(app.active_session_id(), session.as_deref());
        }
        reseed_screen_mode(&mut app, ScreenMode::Fullscreen);
        let agent = app.agents.get(&agent_id).unwrap();
        assert_eq!(agent.hovered_entry, None);
        assert!(!agent.hovered_prompt);
        assert_eq!(agent.prompt.text(), draft);
        assert_eq!(agent.prompt.images.len(), 1);
        assert_eq!(agent.prompt.textarea.elements().len(), 1);
        assert!(!agent.left_mouse_down);
        assert!(agent.deferred_text_press.is_none());
        assert!(!agent.hit_context.hovered);
        assert_eq!(
            agent.scrollback.get_by_id(pinned).unwrap().display_mode(),
            DisplayMode::Expanded
        );
        assert_eq!(
            agent.scrollback.get_by_id(thought).unwrap().display_mode(),
            DisplayMode::Collapsed
        );
    }

    /// Purpose: Keep user-expanded Read and Search entries across repeated screen-mode transitions.
    /// Input: Pinned tool entries and the collapsed modes assigned by minimal rendering.
    /// Output: Each fullscreen return restores the expansion and retains the manual pin.
    #[test]
    fn mode_round_trip_restores_pinned_tool_folds() {
        use crate::scrollback::blocks::tool::{ReadToolCallBlock, ToolCallBlock};
        let _guard = crate::theme::cache::pin_theme();
        mark_theme_resolved();
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let agent_id = *app.agents.keys().next().unwrap();
        let agent = app.agents.get_mut(&agent_id).unwrap();
        let mut appearance = crate::appearance::AppearanceConfig::default();
        appearance.scrollback.scroll.respect_manual_folds = true;
        agent.scrollback.set_appearance(appearance);
        let read = agent
            .scrollback
            .push_block(RenderBlock::ToolCall(ToolCallBlock::Read(
                ReadToolCallBlock::new("read.rs").with_content("read body".to_owned(), 1),
            )));
        let search = agent
            .scrollback
            .push_block(RenderBlock::search("needle", 0, Vec::new()));
        for index in 0..2 {
            agent.scrollback.set_selected(Some(index));
            agent.scrollback.expand_selected();
        }
        for _ in 0..2 {
            reseed_screen_mode(&mut app, ScreenMode::Minimal);
            for id in [read, search] {
                app.agents
                    .get_mut(&agent_id)
                    .unwrap()
                    .scrollback
                    .get_by_id_mut(id)
                    .unwrap()
                    .set_display_mode(DisplayMode::Collapsed);
            }
            reseed_screen_mode(&mut app, ScreenMode::Minimal);
            reseed_screen_mode(&mut app, ScreenMode::Fullscreen);
            for id in [read, search] {
                let entry = app.agents[&agent_id].scrollback.get_by_id(id).unwrap();
                assert_eq!(entry.display_mode(), DisplayMode::Expanded);
                assert!(entry.display_mode_pinned);
            }
        }
    }

    #[test]
    fn switch_notice_does_not_finalize_a_live_stream() {
        let mut state = crate::scrollback::state::ScrollbackState::new();
        let stream = state.push_block(RenderBlock::agent_message("still active"));
        state.set_last_running(true);
        push_block_behind_live_stream(&mut state, RenderBlock::system("switched"));
        assert_eq!(state.entry(1).unwrap().id, stream);
        assert!(state.entry(1).unwrap().is_running);
    }

    #[test]
    fn an_unparked_reader_refuses_the_switch_without_emitting_terminal_bytes() {
        use ratatui::backend::CrosstermBackend;
        use ratatui::layout::Rect;
        let (tx, rx) = std::sync::mpsc::channel();
        let sync = crate::render::draw::WriterSync::new();
        let writer = crate::render::draw::TermWriter::new(tx, sync).unwrap();
        let mut terminal = xai_ratatui_inline::Terminal::with_options(
            CrosstermBackend::new(writer),
            ratatui::TerminalOptions {
                viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 80, 24)),
            },
        )
        .unwrap();
        let paused = AtomicBool::new(false);
        let parked = AtomicBool::new(false);
        let started = std::time::Instant::now();
        let outcome = transition_terminal(
            &mut terminal,
            ScreenMode::Fullscreen,
            ScreenMode::Minimal,
            TransitionSettings {
                minimal_live_rows: 8,
                capture_mouse: true,
            },
            &paused,
            &parked,
        );
        assert!(matches!(outcome, ModeSwitchOutcome::Aborted(_)));
        assert!(!paused.load(Ordering::Acquire));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn a_stalled_writer_refuses_the_switch_with_a_bounded_wait() {
        use ratatui::backend::CrosstermBackend;
        use ratatui::layout::Rect;
        use std::sync::Arc;
        let (tx, rx) = std::sync::mpsc::channel();
        let sync = crate::render::draw::WriterSync::new();
        let writer = crate::render::draw::TermWriter::new(tx, sync).unwrap();
        writer.escape_writer().emit(vec![b'x']).unwrap();
        let mut terminal = xai_ratatui_inline::Terminal::with_options(
            CrosstermBackend::new(writer),
            ratatui::TerminalOptions {
                viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 80, 24)),
            },
        )
        .unwrap();
        let paused = Arc::new(AtomicBool::new(false));
        let parked = Arc::new(AtomicBool::new(false));
        let reader_pause = Arc::clone(&paused);
        let reader_park = Arc::clone(&parked);
        let reader = std::thread::spawn(move || {
            while !reader_pause.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            reader_park.store(true, Ordering::Release);
        });
        let started = std::time::Instant::now();
        let outcome = transition_terminal(
            &mut terminal,
            ScreenMode::Fullscreen,
            ScreenMode::Minimal,
            TransitionSettings {
                minimal_live_rows: 8,
                capture_mouse: true,
            },
            &paused,
            &parked,
        );
        reader.join().unwrap();
        assert!(matches!(outcome, ModeSwitchOutcome::Aborted(_)));
        assert!(!paused.load(Ordering::Acquire));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(rx.try_iter().count(), 1);
    }
    #[test]
    fn mode_round_trip_pauses_hidden_input_and_preserves_hub_and_pr_state() {
        use crate::views::pull_request::summary::Display;
        let _guard = crate::theme::cache::pin_theme();
        mark_theme_resolved();
        let root = tempfile::tempdir().unwrap();
        let hub = xai_grok_tools::implementations::grok_build::agent_hub::store::Hub::create(
            root.path(),
            "mode-test",
        )
        .unwrap();
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let id = *app.agents.keys().next().unwrap();
        let agent = app.agents.get_mut(&id).unwrap();
        agent.active_pane = crate::app::agent_view::AgentPane::Scrollback;
        agent.prompt.set_text("kept main draft");
        agent.hub_browser =
            Some(crate::views::hub_browser::HubBrowserState::open(hub, "me", None).unwrap());
        agent
            .hub_browser
            .as_mut()
            .unwrap()
            .composer
            .set_text("unsent hub post");
        let job = agent.hub_browser.as_mut().unwrap().begin_refresh().unwrap();
        agent.scrollback_search = Some(crate::scrollback::ScrollbackSearchState::open());
        let mut viewer = crate::views::pull_request::Viewer::loading();
        viewer.target = "kept PR target".to_owned();
        agent.pull_request = Some(Box::new(viewer));
        agent.show_workflows = true;
        reseed_screen_mode(&mut app, ScreenMode::Minimal);
        dismiss_fullscreen_only_surfaces(&mut app);
        let agent = app.agents.get_mut(&id).unwrap();
        assert!(agent.hub_browser.is_none());
        assert!(agent.scrollback_search.is_none());
        assert!(!agent.show_workflows);
        assert_eq!(agent.active_pane, crate::app::agent_view::AgentPane::Prompt);
        assert!(!agent.pull_request.as_ref().unwrap().in_column());
        assert!(agent.finish_hub_browser_refresh(
            None,
            job.generation,
            job.run().map_err(|error| error.to_string())
        ));
        reseed_screen_mode(&mut app, ScreenMode::Fullscreen);
        let agent = &app.agents[&id];
        assert_eq!(
            agent.active_pane,
            crate::app::agent_view::AgentPane::Scrollback
        );
        assert_eq!(agent.prompt.text(), "kept main draft");
        assert_eq!(
            agent.hub_browser.as_ref().unwrap().composer.text(),
            "unsent hub post"
        );
        assert!(agent.scrollback_search.is_some());
        assert!(agent.show_workflows);
        assert!(agent.pull_request.as_ref().unwrap().summary.display == Display::Column);
        assert_eq!(
            agent.pull_request.as_ref().unwrap().target,
            "kept PR target"
        );
    }

    #[test]
    fn supported_cards_keep_input_until_the_paused_views_can_restore() {
        let _guard = crate::theme::cache::pin_theme();
        mark_theme_resolved();
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let id = *app.agents.keys().next().unwrap();
        app.agents.get_mut(&id).unwrap().show_workflows = true;
        reseed_screen_mode(&mut app, ScreenMode::Minimal);
        app.agents.get_mut(&id).unwrap().cancel_turn_view =
            Some(crate::views::modal::CancelTurnViewState {
                active_idx: 0,
                running_count: 1,
            });
        reseed_screen_mode(&mut app, ScreenMode::Fullscreen);
        assert!(app.agents[&id].cancel_turn_view.is_some());
        assert!(app.agents[&id].suspended_for_minimal.is_some());
        assert!(!app.agents[&id].show_workflows);
        app.agents.get_mut(&id).unwrap().cancel_turn_view = None;
        restore_suspended_surfaces(&mut app);
        assert!(app.agents[&id].show_workflows);
        assert!(app.agents[&id].suspended_for_minimal.is_none());
    }

    #[test]
    fn a_borrowed_plan_comment_refuses_a_mode_change_and_keeps_its_draft() {
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let id = *app.agents.keys().next().unwrap();
        let agent = app.agents.get_mut(&id).unwrap();
        agent.casual_commenting_range = Some(0..1);
        agent.prompt.set_text("unsaved plan comment");
        crate::app::dispatch::dispatch(
            crate::app::actions::Action::RelaunchInScreenMode { minimal: true },
            &mut app,
        );
        assert!(app.pending_screen_mode_switch.is_none());
        assert_eq!(app.agents[&id].prompt.text(), "unsaved plan comment");
        assert!(app.agents[&id].casual_commenting_range.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn embedded_editor_child_and_unsaved_buffer_survive_a_mode_round_trip() {
        let _guard = crate::theme::cache::pin_theme();
        mark_theme_resolved();
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("unchanged.txt");
        std::fs::write(&path, "on disk").unwrap();
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let id = *app.agents.keys().next().unwrap();
        let mut browser = crate::views::file_browser::FileBrowserState::new(root.path()).unwrap();
        browser.start_mode_test_editor(&path).unwrap();
        browser.handle_paste("unsaved-before-switch\n");
        let until = std::time::Instant::now() + Duration::from_secs(3);
        while !browser
            .mode_test_editor_text()
            .contains("unsaved-before-switch")
        {
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        app.agents.get_mut(&id).unwrap().file_browser = Some(browser);
        reseed_screen_mode(&mut app, ScreenMode::Minimal);
        assert!(!app.agents[&id].file_browser_is_open());
        assert!(app.agents[&id].file_browser.as_ref().unwrap().has_editor());
        reseed_screen_mode(&mut app, ScreenMode::Fullscreen);
        let browser = app
            .agents
            .get_mut(&id)
            .unwrap()
            .file_browser
            .as_mut()
            .unwrap();
        assert!(browser.visible && browser.focused);
        assert!(
            browser
                .mode_test_editor_text()
                .contains("unsaved-before-switch")
        );
        browser.handle_paste("still-live-after-switch\n");
        let until = std::time::Instant::now() + Duration::from_secs(3);
        while !browser
            .mode_test_editor_text()
            .contains("still-live-after-switch")
        {
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), "on disk");
    }
    #[test]
    fn mode_switch_keeps_the_plan_approval_viewer_and_its_input_route() {
        use crate::views::plan_approval_view::{
            PlanApprovalFocus, PlanApprovalViewState, PlanReviewSource,
        };
        let _guard = crate::theme::cache::pin_theme();
        mark_theme_resolved();
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let id = *app.agents.keys().next().unwrap();
        let agent = app.agents.get_mut(&id).unwrap();
        agent.line_viewer =
            crate::views::file_search::line_viewer::LineViewerState::open_markdown_content(
                "plan.md",
                "# Preserved plan".to_owned(),
                None,
            );
        agent.plan_approval_view = Some(PlanApprovalViewState {
            tool_call_id: "plan".to_owned(),
            has_plan: true,
            plan_content: Some("# Preserved plan".to_owned()),
            source: PlanReviewSource::Inline,
            stashed_prompt: Default::default(),
            response_tx: None,
            focus: PlanApprovalFocus::Preview,
            comments: Vec::new(),
            next_comment_id: 0,
            editing_comment_id: None,
            commenting_range: None,
            stashed_feedback_prompt: None,
        });
        reseed_screen_mode(&mut app, ScreenMode::Minimal);
        dismiss_fullscreen_only_surfaces(&mut app);
        assert!(app.agents[&id].line_viewer.is_some());
        assert!(app.agents[&id].plan_approval_view.is_some());
        reseed_screen_mode(&mut app, ScreenMode::Fullscreen);
        assert!(app.agents[&id].line_viewer.is_some());
        assert_eq!(
            app.agents[&id]
                .plan_approval_view
                .as_ref()
                .unwrap()
                .plan_content
                .as_deref(),
            Some("# Preserved plan")
        );
    }
}
