/*
Purpose: Check the sidebar with synthetic sessions and a terminal cell buffer.
Input: Open agents, saved threads and user input.
Output: Assertions on layout, focus, session paths, pins and alerts.
*/

use super::*;
use crate::app::actions::Action;
use crate::app::agent_view::test_agent_view;
use crate::app::app_view::{ActiveView, AppView, InputOutcome, tests::test_app_with_agent};
use crate::app::dispatch::dispatch;
use crate::app::turn_completion::push_turn_terminal_marker;
use crate::scrollback::blocks::SessionEvent;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::buffer::Buffer;

fn history_thread(id: &str, root: &str, cwd: &str) -> Thread {
    Thread {
        id: Some(id.into()),
        agent: None,
        title: id.into(),
        root: root.into(),
        cwd: cwd.into(),
        status: Status::Idle,
    }
}

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn draw(app: &mut AppView, width: u16, height: u16) -> (Option<Rect>, String) {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    let ActiveView::Agent(id) = app.active_view else {
        panic!("no active chat")
    };
    app.tooltips.begin_frame();
    let chat = app
        .projects
        .draw(&mut buf, area, &app.agents, id, &mut app.tooltips);
    app.tooltips.end_frame(std::time::Instant::now());
    let mut text = String::new();
    for y in 0..height {
        for x in 0..app.projects.area.width {
            text.push_str(buf[(x, y)].symbol());
        }
        text.push('\n');
    }
    (chat, text)
}

fn open(app: &mut AppView, history: History) {
    let effects = dispatch(Action::ToggleProjects, app);
    assert!(matches!(effects.as_slice(), [Effect::FetchProjects(_)]));
    app.projects.apply_history(Ok(history));
}

#[test]
fn one_project_per_repo_and_no_duplicate_live_thread() {
    let mut app = test_app_with_agent();
    let mut history = History::default();
    history.roots.insert("/tmp".into(), "/repo".into());
    history.threads = vec![
        history_thread("test-session", "/repo", "/tmp"),
        history_thread("fix-picker", "/repo", "/worktrees/picker"),
        history_thread("other-chat", "/tools", "/tools"),
    ];
    open(&mut app, history);
    let (chat, text) = draw(&mut app, 132, 18);
    assert_eq!(chat, Some(Rect::new(33, 0, 99, 18)));
    assert_eq!(text.matches("▾ repo").count(), 1, "{text}");
    assert_eq!(text.matches("☆").count(), 5, "{text}");
    assert!(text.contains("▾ tools"));
    let row = text
        .lines()
        .position(|line| line.contains("fix-picker"))
        .unwrap() as u16;
    let event = mouse(MouseEventKind::Down(MouseButton::Left), 10, row);
    assert!(matches!(app.handle_input(&event),
        InputOutcome::Action(Action::LoadSession(id, Some(cwd), false))
        if id == "fix-picker" && cwd == PathBuf::from("/worktrees/picker")));
}

#[test]
fn global_pins_are_independent_of_project_visibility_and_order() {
    let mut app = test_app_with_agent();
    let mut history = History::default();
    history.threads = vec![
        history_thread("review", "/repo", "/repo"),
        history_thread("design", "/tools", "/tools"),
    ];
    history.prefs.projects.insert("/tools".into());
    history.prefs.threads.insert("review".into());
    history.prefs.hidden.insert("/repo".into());
    open(&mut app, history);
    let (_, text) = draw(&mut app, 120, 20);
    assert_eq!(text.matches("review").count(), 1);
    assert!(text.find("review").unwrap() < text.find("Projects").unwrap());
    assert!(text.find("▾ tools").unwrap() < text.find("▾ tmp").unwrap());
    assert!(text.contains("Hidden (1)"));
    let event = mouse(MouseEventKind::Down(MouseButton::Left), 29, 2);
    assert!(matches!(app.handle_input(&event),
        InputOutcome::Action(Action::EditProjectList(Edit::Thread(id))) if id == "review"));
}

#[test]
fn keyboard_switch_keeps_a_draft_and_closes_the_narrow_picker() {
    let mut app = test_app_with_agent();
    app.agents[&AgentId(0)].prompt.set_text("keep my draft");
    let mut second = test_agent_view(Some("second"), "/tmp".into());
    second.session.id = AgentId(1);
    second.active_subagent = Some("child".into());
    second.last_active_at = None;
    app.agents.insert(AgentId(1), second);
    open(&mut app, History::default());
    assert!(draw(&mut app, 80, 14).0.is_none());
    app.handle_input(&key(KeyCode::Down));
    let InputOutcome::Action(action) = app.handle_input(&key(KeyCode::Enter)) else {
        panic!("expected the next live thread")
    };
    dispatch(action, &mut app);
    assert!(matches!(app.active_view, ActiveView::Agent(AgentId(1))));
    assert!(app.active_agent().unwrap().active_subagent.is_none());
    assert!(!app.projects.open);
    assert_eq!(app.agents.len(), 2);
    assert_eq!(app.agents[&AgentId(0)].prompt.text(), "keep my draft");
}

#[test]
fn sidebar_focus_protects_the_draft_from_editing_shortcuts() {
    let mut app = test_app_with_agent();
    app.agents[&AgentId(0)].prompt.set_text("unsent draft");
    open(&mut app, History::default());
    let ctrl_u = Event::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    let dashboard = Event::Key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::CONTROL));
    for width in [120, 80] {
        draw(&mut app, width, 18);
        assert!(matches!(app.handle_input(&ctrl_u), InputOutcome::Unchanged));
        assert_eq!(app.active_agent().unwrap().prompt.text(), "unsent draft");
        assert!(app.projects.focused());
        assert!(matches!(
            app.handle_input(&dashboard),
            InputOutcome::Action(Action::OpenDashboard)
        ));
    }
    app.handle_input(&key(KeyCode::Esc));
    assert!(app.projects.input(&ctrl_u).is_none());
}

#[test]
fn wheel_scroll_only_moves_the_sidebar_and_escape_returns_focus() {
    let mut app = test_app_with_agent();
    let mut history = History::default();
    for i in 0..12 {
        let folder = format!("/repo-{i}");
        history
            .threads
            .push(history_thread(&format!("chat-{i}"), &folder, &folder));
    }
    open(&mut app, history);
    draw(&mut app, 120, 8);
    app.handle_input(&mouse(MouseEventKind::ScrollDown, 4, 3));
    assert_eq!(app.projects.offset, 3);
    app.handle_input(&key(KeyCode::Esc));
    assert!(!app.projects.focused());
    assert!(app.projects.open);
    app.handle_input(&key(KeyCode::F(6)));
    assert!(app.projects.focused());
    app.handle_input(&key(KeyCode::Char('q')));
    assert!(!app.projects.open);
}

/*
Purpose: Check that only a visible divider can capture a drag.
Input: A project row, mouse events and changes to the window width.
Output: The divider follows the mouse and leaves enough space for both panes.
*/
#[test]
fn divider_resizes_without_pinning_and_cancels_in_the_narrow_picker() {
    let mut app = test_app_with_agent();
    open(&mut app, History::default());
    let (_, text) = draw(&mut app, 120, 18);
    assert_eq!(text.lines().nth(9).unwrap().chars().last(), Some('┋'));
    let left = MouseButton::Left;
    let down = MouseEventKind::Down(left);
    let drag = MouseEventKind::Drag(left);
    let up = MouseEventKind::Up(left);
    assert!(matches!(
        app.handle_input(&mouse(down, 31, 2)),
        InputOutcome::Changed
    ));
    app.handle_input(&mouse(drag, 42, 2));
    assert_eq!(draw(&mut app, 120, 18).0.unwrap().x, 43);
    app.handle_input(&mouse(up, 48, 20));
    assert!(!app.projects.divider.dragging);
    assert_eq!(draw(&mut app, 120, 18).0.unwrap().x, 49);
    assert_eq!(draw(&mut app, 200, 18).0.unwrap().x, 81);

    app.handle_input(&mouse(down, 80, 0));
    app.handle_input(&mouse(drag, 0, 0));
    assert_eq!(draw(&mut app, 200, 18).0.unwrap().x, 24);
    app.handle_input(&mouse(drag, 199, 0));
    assert_eq!(draw(&mut app, 200, 18).0.unwrap().width, 64);
    let (chat, text) = draw(&mut app, 99, 18);
    assert!(chat.is_none());
    assert!(!text.contains('┋'));
    assert!(!app.projects.divider.dragging);
    app.handle_input(&mouse(up, 20, 2));
    assert_eq!(draw(&mut app, 200, 18).0.unwrap().width, 64);
}

#[test]
fn only_a_successful_live_turn_marks_a_thread_finished() {
    let mut agent = test_agent_view(Some("first"), "/tmp".into());
    let success = || Some(SessionEvent::TurnCompleted { elapsed: None });
    agent.session.loading_replay = true;
    push_turn_terminal_marker(&mut agent, success(), None);
    assert!(!agent.unread_completion);
    agent.session.loading_replay = false;
    push_turn_terminal_marker(&mut agent, success(), None);
    assert_eq!(status(&agent), Status::Finished);
    agent.cancel_turn_view = Some(crate::views::modal::CancelTurnViewState {
        active_idx: 0,
        running_count: 1,
    });
    assert_eq!(status(&agent), Status::NeedsInput);
    agent.cancel_turn_view = None;
    push_turn_terminal_marker(
        &mut agent,
        Some(SessionEvent::TurnCancelled {
            elapsed: Default::default(),
        }),
        None,
    );
    assert_eq!(status(&agent), Status::Idle);
}

fn test_terminal(
    width: u16,
) -> (
    crate::render::draw::PagerTerminal,
    std::sync::mpsc::Receiver<crate::render::draw::WriterPayload>,
) {
    use crate::render::draw::{TermWriter, WriterSync};
    use ratatui::{TerminalOptions, Viewport, backend::CrosstermBackend};
    let (tx, rx) = std::sync::mpsc::channel();
    let writer = TermWriter::new(tx, WriterSync::new()).unwrap();
    let backend = CrosstermBackend::new(writer);
    let terminal = xai_ratatui_inline::Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Fixed(Rect::new(0, 0, width, 35)),
        },
    )
    .unwrap();
    (terminal, rx)
}

#[test]
#[serial_test::serial(MEMORY_RELEASE_DEFER)]
fn narrow_picker_clears_chat_images() {
    use crate::terminal::image::{GraphicsProtocol, set_protocol_for_test};
    let _protocol = set_protocol_for_test(GraphicsProtocol::Kitty);
    let (mut terminal, _rx) = test_terminal(80);
    let mut app = test_app_with_agent();
    let agent = &mut app.agents[&AgentId(0)];
    agent.inline_media_ids.insert("/tmp/preview.png".into(), 5);
    agent.inline_media_active = true;
    open(&mut app, History::default());
    app.draw(&mut terminal);
    assert!(app.projects.narrow);
    let agent = app.active_agent().unwrap();
    assert!(agent.inline_media_ids.is_empty());
    assert!(!agent.inline_media_active);
}

/*
Purpose: Verify the split in the real frame, with the file browser open.
Input: A synthetic chat, user draft and fixed terminal viewport.
Output: Checks for composer bounds, completion state and file browser access.
*/
#[test]
#[serial_test::serial(MEMORY_RELEASE_DEFER)]
fn split_reserves_the_composer_and_clears_seen_completions() {
    let (mut terminal, _rx) = test_terminal(160);
    let mut app = test_app_with_agent();
    let root = tempfile::tempdir().unwrap();
    let agent = &mut app.agents[&AgentId(0)];
    agent.session.cwd = root.path().to_path_buf();
    agent.prompt.set_text("unsent draft");
    agent.unread_completion = true;
    agent.open_file_browser();
    open(&mut app, History::default());
    app.draw(&mut terminal);
    let agent = app.active_agent().unwrap();
    assert!(agent.file_browser_can_draw());
    assert_eq!(agent.prompt.text(), "unsent draft");
    assert_eq!(app.projects.area.width, 40);
    assert!(agent.pane_areas.prompt.x >= app.projects.area.right());
    assert!(!agent.unread_completion);

    app.handle_input(&key(KeyCode::Esc));
    for (kind, x) in [
        (MouseEventKind::Down(MouseButton::Left), 39),
        (MouseEventKind::Drag(MouseButton::Left), 54),
        (MouseEventKind::Up(MouseButton::Left), 59),
    ] {
        assert!(matches!(
            app.handle_input(&mouse(kind, x, 3)),
            InputOutcome::Changed
        ));
        app.draw(&mut terminal);
        assert_eq!(app.projects.area.right(), x + 1);
    }
    let agent = app.active_agent().unwrap();
    assert!(agent.pane_areas.prompt.x >= 60);
    assert!(agent.file_browser_can_draw());
    assert!(!app.projects.focused());
    assert_eq!(agent.prompt.text(), "unsent draft");
}

#[test]
fn collapsed_projects_keep_attention_and_pins() {
    let mut app = test_app_with_agent();
    let mut history = History::default();
    history
        .threads
        .push(history_thread("pinned", "/tmp", "/tmp/topic"));
    history.prefs.threads.insert("pinned".into());
    app.agents[&AgentId(0)].cancel_turn_view = Some(crate::views::modal::CancelTurnViewState {
        active_idx: 0,
        running_count: 1,
    });
    open(&mut app, history);
    draw(&mut app, 132, 18);
    app.handle_input(&key(KeyCode::Up));
    app.handle_input(&key(KeyCode::Enter));
    let (_, text) = draw(&mut app, 132, 18);
    assert!(text.contains("pinned"), "{text}");
    let header = text.lines().find(|s| s.contains("▸ tmp")).unwrap();
    assert!(header.contains('!'));
    assert!(!text.contains("test-ses"));
}

#[test]
fn tooltip_shows_clipped_titles_and_preserves_clicks_and_focus() {
    let mut app = test_app_with_agent();
    let mut history = History::default();
    let title = "Audit the sidebar and preserve the draft";
    history
        .threads
        .push(history_thread(title, "/repo", "/repo"));
    open(&mut app, history);
    let (chat, before) = draw(&mut app, 128, 18);
    let row = before.lines().position(|l| l.contains("Audit")).unwrap() as u16;
    let selected = app.projects.selected;
    assert!(!before.contains("preserve"));
    app.handle_input(&mouse(MouseEventKind::Moved, 8, row));
    assert_eq!(draw(&mut app, 128, 18).1, before);
    let at = app.tooltips.deadline().unwrap();
    assert!(app.tooltips.reveal(at));
    let (after_chat, text) = draw(&mut app, 128, 18);
    assert_eq!(chat, after_chat);
    assert!(text.contains("preserve the draft"), "{text}");
    assert_eq!(app.projects.selected, selected);
    assert!(matches!(
        app.handle_input(&mouse(MouseEventKind::Moved, 29, row)),
        InputOutcome::Changed
    ));
    assert_eq!(draw(&mut app, 128, 18).1, before);
    assert!(app.tooltips.reveal(app.tooltips.deadline().unwrap()));
    assert!(
        draw(&mut app, 128, 18)
            .1
            .contains("Pin chat above projects")
    );
    let press = mouse(MouseEventKind::Down(MouseButton::Left), 29, row);
    assert!(matches!(
        app.handle_input(&press),
        InputOutcome::Action(Action::EditProjectList(Edit::Thread(id))) if id == title
    ));
    assert!(app.tooltips.deadline().is_none());
}

#[test]
fn tooltip_ignores_short_titles_and_cancels_on_other_input() {
    let mut app = test_app_with_agent();
    open(&mut app, History::default());
    draw(&mut app, 128, 18);
    app.handle_input(&mouse(MouseEventKind::Moved, 4, 2));
    assert!(app.tooltips.deadline().is_none());
    for event in [
        key(KeyCode::Down),
        mouse(MouseEventKind::ScrollDown, 4, 3),
        mouse(MouseEventKind::Drag(MouseButton::Left), 29, 2),
        Event::FocusLost,
        Event::Resize(120, 16),
    ] {
        app.handle_input(&mouse(MouseEventKind::Moved, 26, 2));
        assert!(app.tooltips.deadline().is_some());
        app.handle_input(&event);
        assert!(app.tooltips.deadline().is_none());
    }
}
