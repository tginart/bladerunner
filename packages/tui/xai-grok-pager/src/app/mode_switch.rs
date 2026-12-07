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
    agent.prompt.set_screen_mode(mode);
    let _ = agent.handle_mouse(&crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column: u16::MAX,
        row: u16::MAX,
        modifiers: crossterm::event::KeyModifiers::empty(),
    });
    if !mode.is_minimal() {
        agent.scrollback.reapply_thinking_fold_policy();
    }
    for child in agent.subagent_views.values_mut() {
        reseed_agent_screen_mode(child, mode);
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
    agent.line_viewer = None;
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
        for mode in [
            ScreenMode::Minimal,
            ScreenMode::Fullscreen,
            ScreenMode::Minimal,
        ] {
            reseed_screen_mode(&mut app, mode);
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
        assert_eq!(agent.prompt.text(), "kept draft 日本語");
        assert_eq!(
            agent.scrollback.get_by_id(pinned).unwrap().display_mode(),
            DisplayMode::Expanded
        );
        assert_eq!(
            agent.scrollback.get_by_id(thought).unwrap().display_mode(),
            DisplayMode::Collapsed
        );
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
}
