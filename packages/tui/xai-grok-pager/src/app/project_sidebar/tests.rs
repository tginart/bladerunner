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

fn render_sidebar(app: &mut AppView, width: u16, height: u16) -> (Option<Rect>, Buffer) {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    let ActiveView::Agent(id) = app.active_view else {
        panic!("no active chat")
    };
    app.tooltips.begin_frame();
    let chat = app.projects.draw(
        &mut buf,
        area,
        &app.agents,
        id,
        app.current_ui.project_thread_page_size(),
        &mut app.tooltips,
    );
    app.tooltips.end_frame(std::time::Instant::now());
    (chat, buf)
}

fn draw(app: &mut AppView, width: u16, height: u16) -> (Option<Rect>, String) {
    let (chat, buf) = render_sidebar(app, width, height);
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

/*
Purpose: Check that the sleep marker follows the open chat across focus changes.
Input: A saved chat, then a live agent with the same session ID.
Output: The marker returns only when the agent leaves this window.
*/
#[test]
fn sleep_marker_tracks_open_chats_even_after_a_switch() {
    let mut app = test_app_with_agent();
    let mut history = History::default();
    history
        .threads
        .push(history_thread("review", "/tmp", "/tmp"));
    open(&mut app, history);
    let (_, text) = draw(&mut app, 128, 18);
    let row = text
        .lines()
        .position(|s| s.starts_with(" ᶻᶻ review"))
        .unwrap() as u16;
    app.handle_input(&mouse(MouseEventKind::Moved, 2, row));
    assert!(app.tooltips.reveal(app.tooltips.deadline().unwrap()));
    assert!(
        draw(&mut app, 128, 18)
            .1
            .contains("Not open in this window")
    );
    assert!(matches!(action(&mut app, click(2, row)),
        Action::LoadSession(id, _, false) if id == "review"));

    let mut agent = test_agent_view(Some("review"), "/tmp".into());
    agent.session.id = AgentId(1);
    agent.display_name = Some("review".into());
    app.agents.insert(AgentId(1), agent);
    for id in [AgentId(1), AgentId(0)] {
        dispatch(Action::FocusProjectThread(id), &mut app);
        let (_, text) = draw(&mut app, 128, 18);
        assert_eq!(text.matches("review").count(), 1, "{text}");
        let line = text.lines().find(|line| line.contains("review")).unwrap();
        assert_eq!(line.chars().position(|c| c == 'r'), Some(4), "{text}");
        assert!(!line.contains('ᶻ'), "{text}");
    }
    app.agents.shift_remove(&AgentId(1));
    assert!(draw(&mut app, 128, 18).1.contains("ᶻᶻ review"));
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
    assert!(text.contains("ᶻᶻ review"), "{text}");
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

fn many_chats() -> History {
    let mut history = History::default();
    for root in ["/tmp", "/tools"] {
        for i in 1..=12 {
            let title = format!("{}-{i:02}", &root[1..]);
            history.threads.push(history_thread(&title, root, root));
        }
    }
    history
}

fn click(x: u16, y: u16) -> Event {
    mouse(MouseEventKind::Down(MouseButton::Left), x, y)
}

fn action(app: &mut AppView, event: Event) -> Action {
    let InputOutcome::Action(action) = app.handle_input(&event) else {
        panic!("expected an action for {event:?}");
    };
    action
}

#[test]
fn new_chat_uses_selected_root_even_when_all_chats_are_pinned() {
    let mut app = test_app_with_agent();
    app.next_agent_id = 1;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut history = History::default();
    let mut saved = history_thread("review", "/repo", "/repo/worktree");
    saved.root = root.to_owned();
    history.threads.push(saved);
    history.prefs.threads.insert("review".into());
    app.agents[&AgentId(0)].prompt.set_text("keep my draft");
    app.agents[&AgentId(0)].session.is_worktree = true;
    open(&mut app, history);
    let (_, text) = draw(&mut app, 120, 15);
    let y = text
        .lines()
        .position(|line| line.contains("▾ ") && !line.contains("▾ tmp"))
        .unwrap() as u16;
    app.handle_input(&click(6, y));
    let (_, text) = draw(&mut app, 120, 15);
    assert!(text.lines().nth(y as usize).unwrap().contains("▸"));
    let new_chat = action(&mut app, click(23, y));
    let effects = dispatch(new_chat, &mut app);
    assert!(matches!(&effects[..], [Effect::CreateSession { cwd, .. }] if cwd == root));
    let agent = app.active_agent().unwrap();
    assert_eq!(agent.session.cwd, root);
    assert!(!agent.session.is_worktree);
    assert!(agent.prompt.text().is_empty());
    assert_eq!(app.cwd, Path::new("/tmp"));
    assert_eq!(app.agents[&AgentId(0)].prompt.text(), "keep my draft");
    assert!(!app.projects.collapsed.contains(root));
    assert!(!app.projects.focused());
    assert!(draw(&mut app, 120, 15).1.contains("loading..."));
}

#[test]
fn plus_starts_a_new_worktree_for_the_clicked_project_by_default() {
    let mut app = test_app_with_agent();
    app.next_agent_id = 1;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let mut history = History::default();
    history.prefs.projects.insert(dir.path().to_owned());
    open(&mut app, history);
    let (_, text) = draw(&mut app, 120, 16);
    let name = dir.path().file_name().unwrap().to_str().unwrap();
    let y = text.lines().position(|line| line.contains(name)).unwrap() as u16;
    let new_chat = action(&mut app, click(23, y));
    let effects = dispatch(new_chat, &mut app);
    assert!(
        matches!(&effects[..], [Effect::CreateWorktreeSession { source_cwd, load_session_id: None, .. }]
        if source_cwd == dir.path())
    );
    assert_eq!(app.cwd, Path::new("/tmp"));
    assert!(!app.projects.focused());
}

#[test]
fn project_shortcut_uses_the_main_folder_when_worktrees_are_off() {
    let mut app = test_app_with_agent();
    app.next_agent_id = 1;
    app.new_session_worktree_mode = crate::app::app_view::WorktreeMode::Always;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let mut history = History::default();
    history.prefs.projects.insert(dir.path().to_owned());
    open(&mut app, history);
    draw(&mut app, 80, 16);
    app.handle_input(&key(KeyCode::Up));
    app.handle_input(&key(KeyCode::Up));
    dispatch(Action::SetProjectChatWorktrees(false), &mut app);
    let new_chat = action(&mut app, key(KeyCode::Char('+')));
    let effects = dispatch(new_chat, &mut app);
    assert!(matches!(&effects[..], [Effect::CreateSession { cwd, .. }] if cwd == dir.path()));
    assert_eq!(app.active_agent().unwrap().session.cwd, dir.path());
    assert!(!app.projects.open);
}

#[test]
fn shortcuts_use_the_selected_thread_and_obey_the_startup_gate() {
    let mut app = test_app_with_agent();
    let mut history = History::default();
    history
        .threads
        .push(history_thread("a", "/tools", "/tools/topic"));
    open(&mut app, history);
    draw(&mut app, 120, 15);
    app.handle_input(&key(KeyCode::Down));
    app.handle_input(&key(KeyCode::Down));
    let ctrl = |c| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
    assert!(matches!(action(&mut app, ctrl('t')),
        Action::EditProjectList(Edit::Thread(id)) if id == "a"));
    assert!(matches!(action(&mut app, key(KeyCode::Char('n'))),
        Action::NewProjectChat(root) if root == Path::new("/tools")));
    app.handle_input(&ctrl('n'));
    assert!(matches!(action(&mut app, ctrl('n')),
        Action::NewProjectChat(root) if root == Path::new("/tools")));
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    assert!(dispatch(Action::NewProjectChat(missing), &mut app).is_empty());
    app.trust_state = crate::app::app_view::TrustState::Pending {
        workspace: dir.path().to_owned(),
    };
    assert!(dispatch(Action::NewProjectChat(dir.path().to_owned()), &mut app).is_empty());
    assert_eq!(app.agents.len(), 1);
    assert!(app.projects.focused());
}

#[test]
fn wheel_and_page_arrows_scroll_only_the_target_project_until_the_edge() {
    let mut app = test_app_with_agent();
    open(&mut app, many_chats());
    let (_, text) = draw(&mut app, 120, 14);
    assert!(text.contains("1–5/13"), "{text}");
    assert!(!text.contains("tmp-05"));
    assert!(text.contains("tools-01"));
    app.handle_input(&mouse(MouseEventKind::ScrollDown, 7, 4));
    let (_, text) = draw(&mut app, 120, 14);
    assert!(text.contains("4–8/13") && text.contains("tmp-07"), "{text}");
    assert_eq!(app.projects.offset, 0);
    app.handle_input(&mouse(MouseEventKind::ScrollDown, 7, 10));
    let (_, text) = draw(&mut app, 120, 14);
    assert!(
        text.contains("4–8/12") && text.contains("tools-04"),
        "{text}"
    );
    assert!(text.contains("tmp-03"));
    app.handle_input(&click(1, 7));
    let (_, text) = draw(&mut app, 120, 14);
    assert!(
        text.contains("9–13/13") && text.contains("tmp-12"),
        "{text}"
    );
    assert_eq!(app.projects.offset, 0);
    app.handle_input(&mouse(MouseEventKind::ScrollDown, 7, 5));
    assert_eq!(app.projects.offset, 2);
    assert!(matches!(action(&mut app, click(6, 5)),
        Action::LoadSession(id, _, false) if id == "tmp-12"));
}

#[test]
fn fixed_size_changes_take_effect_without_a_resize_or_selection_change() {
    let mut app = test_app_with_agent();
    open(&mut app, many_chats());
    assert!(draw(&mut app, 120, 22).1.contains("1–5/13"));
    dispatch(Action::SetProjectThreadPageSize(8), &mut app);
    assert!(draw(&mut app, 120, 22).1.contains("1–8/13"));
    app.handle_input(&key(KeyCode::PageDown));
    dispatch(Action::SetProjectThreadPageSize(2), &mut app);
    let (_, text) = draw(&mut app, 120, 22);
    assert!(text.contains("8–9/13") && text.contains("1–2/12"), "{text}");
    assert!(matches!(action(&mut app, key(KeyCode::Enter)),
        Action::LoadSession(id, _, false) if id == "tmp-08"));
}

#[test]
fn adaptive_pages_resize_and_reclaim_space_from_collapsed_projects() {
    let mut app = test_app_with_agent();
    app.current_ui.set_project_thread_page_size(0);
    open(&mut app, many_chats());
    let (_, text) = draw(&mut app, 120, 20);
    assert!(text.contains("1–7/13") && text.contains("1–7/12"), "{text}");
    let (_, text) = draw(&mut app, 120, 14);
    assert!(text.contains("1–4/13") && text.contains("1–4/12"), "{text}");
    app.handle_input(&key(KeyCode::Char('c')));
    let (_, text) = draw(&mut app, 120, 14);
    assert!(text.contains("▸ tmp") && text.contains("1–8/12"), "{text}");
    app.handle_input(&key(KeyCode::Char('c')));
    let (_, text) = draw(&mut app, 120, 14);
    assert!(text.contains("1–4/13") && text.contains("1–4/12"), "{text}");
    assert_eq!(app.projects.max_offset(), 0);
}

#[test]
fn adaptive_pages_share_spare_rows_and_reserve_pins_and_hidden_items() {
    let mut app = test_app_with_agent();
    app.current_ui.set_project_thread_page_size(0);
    let mut history = many_chats();
    history
        .threads
        .retain(|t| t.root == Path::new("/tmp") || t.title == "tools-01");
    history.prefs.threads.insert("tmp-12".into());
    history.prefs.hidden.insert("/hidden".into());
    history.prefs.projects.insert("/empty".into());
    open(&mut app, history);
    let (_, text) = draw(&mut app, 120, 18);
    assert!(
        text.contains("1–7/12") && text.contains("tools-01"),
        "{text}"
    );
    assert_eq!(app.projects.max_offset(), 0);
    app.handle_input(&click(5, 15));
    let (_, text) = draw(&mut app, 120, 18);
    assert!(
        text.contains("1–6/12") && text.contains("Restore hidden"),
        "{text}"
    );
    assert_eq!(app.projects.max_offset(), 0);
}

#[test]
fn one_row_pages_allow_both_arrows_and_never_skip_a_chat() {
    let mut app = test_app_with_agent();
    app.current_ui.set_project_thread_page_size(0);
    open(&mut app, many_chats());
    draw(&mut app, 120, 7);
    app.handle_input(&mouse(MouseEventKind::ScrollDown, 6, 3));
    let (_, text) = draw(&mut app, 120, 7);
    assert!(text.contains("↑↓ᶻtmp-01"), "{text}");
    app.handle_input(&click(2, 3));
    assert!(draw(&mut app, 120, 7).1.contains("tmp-02"));
    app.handle_input(&click(1, 3));
    assert!(draw(&mut app, 120, 7).1.contains("tmp-01"));
}

#[test]
fn keyboard_reaches_every_chat_and_c_toggles_without_hiding() {
    let mut app = test_app_with_agent();
    open(&mut app, many_chats());
    draw(&mut app, 120, 16);
    for i in 1..=12 {
        app.handle_input(&key(KeyCode::Down));
        let row = &app.projects.rows[app.projects.selected];
        assert!(matches!(row, Row::Thread(t) if t.title == format!("tmp-{i:02}")));
    }
    app.handle_input(&key(KeyCode::Char('c')));
    let (_, text) = draw(&mut app, 120, 16);
    assert!(text.contains("▸ tmp") && !text.contains("tmp-12"), "{text}");
    assert!(matches!(
        app.projects.rows[app.projects.selected],
        Row::Project(..)
    ));
    app.handle_input(&key(KeyCode::Char('c')));
    let (_, text) = draw(&mut app, 120, 16);
    assert!(text.contains("▾ tmp") && text.contains("tmp-12"), "{text}");
    assert!(app.projects.history.prefs.hidden.is_empty());
    app.handle_input(&key(KeyCode::Down));
    app.handle_input(&key(KeyCode::PageUp));
    let (_, text) = draw(&mut app, 120, 16);
    assert!(text.contains("4–8/13"), "{text}");
    assert!(matches!(action(&mut app, key(KeyCode::Enter)),
        Action::LoadSession(id, _, false) if id == "tmp-03"));
}

#[test]
fn hiding_and_restoring_a_pin_keeps_the_live_chat_and_draft() {
    let mut app = test_app_with_agent();
    app.agents[&AgentId(0)].prompt.set_text("draft");
    let mut history = History::default();
    history
        .threads
        .push(history_thread("test-session", "/tmp", "/tmp"));
    history.prefs.threads.insert("test-session".into());
    open(&mut app, history);
    draw(&mut app, 120, 16);
    for event in [key(KeyCode::Char('h')), click(26, 2)] {
        assert!(matches!(action(&mut app, event),
            Action::EditProjectList(Edit::ThreadVisibility(id)) if id == "test-session"));
    }
    let mut prefs = Preferences::default();
    prefs.threads.insert("test-session".into());
    prefs.hidden_threads.insert("test-session".into());
    app.projects.apply_edit(Ok(prefs));
    let (_, text) = draw(&mut app, 120, 16);
    assert!(
        !text.contains("Pinned") && !text.contains("test-ses"),
        "{text}"
    );
    assert!(text.contains("▾ tmp") && text.contains("Hidden (1)"));
    app.handle_input(&click(5, 3));
    let (_, text) = draw(&mut app, 120, 16);
    assert!(text.contains("test-ses"), "{text}");
    assert!(matches!(action(&mut app, click(5, 4)),
        Action::EditProjectList(Edit::ThreadVisibility(id)) if id == "test-session"));
    let mut prefs = Preferences::default();
    prefs.threads.insert("test-session".into());
    app.projects.apply_edit(Ok(prefs));
    let (_, text) = draw(&mut app, 120, 16);
    assert!(text.contains("Pinned") && text.contains("★"));
    assert!(!text.contains("Hidden"));
    assert_eq!(app.active_agent().unwrap().prompt.text(), "draft");
}

fn buffer(app: &mut AppView, width: u16) -> Buffer {
    render_sidebar(app, width, 18).1
}

#[test]
fn hover_highlights_only_the_target_and_leaves_focus_and_selection_alone() {
    let theme = crate::theme::Theme::current();
    let mut app = test_app_with_agent();
    let mut history = many_chats();
    history.prefs.hidden.insert("/other".into());
    history.prefs.hidden_threads.insert("tmp-10".into());
    open(&mut app, history);
    draw(&mut app, 120, 18);
    app.handle_input(&key(KeyCode::Esc));
    let selected = app.projects.selected;
    for (x, y, hint) in [
        (26, 0, "Refresh history"),
        (29, 0, "Close sidebar"),
        (4, 2, "Collapse project"),
        (23, 2, "New chat in project"),
        (26, 2, "Hide project"),
        (29, 2, "Pin project"),
        (4, 4, "Open chat"),
        (26, 4, "Hide chat"),
        (29, 4, "Pin chat"),
        (1, 7, "More chats"),
        (4, 14, "Show hidden items"),
        (31, 8, "Drag to resize"),
    ] {
        assert!(
            matches!(
                app.handle_input(&mouse(MouseEventKind::Moved, x, y)),
                InputOutcome::Changed
            ),
            "{hint}"
        );
        let (_, text) = draw(&mut app, 120, 18);
        assert!(text.contains(hint), "{hint}: {text}");
        let buf = buffer(&mut app, 120);
        if x == 31 {
            assert_eq!(buf[(x, y)].fg, theme.path);
        } else if x == 4 {
            assert_eq!(buf[(x, y)].bg, theme.bg_hover);
        } else {
            assert_eq!(buf[(x, y)].bg, theme.path);
            if y > 0 {
                assert_eq!(buf[(4, y)].bg, theme.bg_hover);
            }
        }
        assert_eq!(app.projects.selected, selected);
        assert!(!app.projects.focused());
    }
    app.handle_input(&mouse(MouseEventKind::Moved, 26, 4));
    app.handle_input(&mouse(MouseEventKind::Moved, 50, 4));
    assert_eq!(buffer(&mut app, 120)[(26, 4)].bg, theme.bg_dark);
    app.handle_input(&click(5, 14));
    app.handle_input(&mouse(MouseEventKind::Moved, 4, 15));
    assert!(
        draw(&mut app, 120, 18)
            .1
            .contains("Restore project (Enter)")
    );
    app.handle_input(&mouse(MouseEventKind::ScrollDown, 4, 15));
    app.handle_input(&mouse(MouseEventKind::Moved, 4, 15));
    assert!(draw(&mut app, 120, 18).1.contains("Restore chat (Enter)"));
}

#[test]
fn narrow_hover_survives_a_redraw_and_wide_titles_do_not_shift_controls() {
    let mut app = test_app_with_agent();
    app.agents[&AgentId(0)].display_name = Some("猫".repeat(50));
    open(&mut app, History::default());
    for width in [80, 120] {
        let _ = buffer(&mut app, width);
        let x = app.projects.area.right() - 6;
        app.handle_input(&mouse(MouseEventKind::Moved, x, 3));
        let buf = buffer(&mut app, width);
        assert_eq!(buf[(x, 3)].symbol(), "−");
        assert_eq!(buf[(x, 3)].bg, crate::theme::Theme::current().path);
        assert!(matches!(action(&mut app, click(x, 3)),
            Action::EditProjectList(Edit::ThreadVisibility(id)) if id == "test-session"));
    }
}

#[test]
fn footer_buttons_match_their_hover_labels_and_keys_at_minimum_width() {
    let mut app = test_app_with_agent();
    open(&mut app, History::default());
    draw(&mut app, 120, 18);
    app.handle_input(&click(31, 2));
    app.handle_input(&mouse(MouseEventKind::Up(MouseButton::Left), 23, 2));
    let (_, text) = draw(&mut app, 120, 18);
    let footer = text.lines().nth(16).unwrap();
    assert_eq!(app.projects.area.width, 24);
    for (key, hint) in [
        ('n', "New chat"),
        ('c', "Collapse"),
        ('p', "Pin chat"),
        ('h', "Hide chat"),
    ] {
        let x = footer.chars().position(|c| c == key).unwrap() as u16;
        app.handle_input(&mouse(MouseEventKind::Moved, x, 16));
        assert!(draw(&mut app, 120, 18).1.contains(hint), "{footer}");
        assert_eq!(
            buffer(&mut app, 120)[(x, 16)].bg,
            crate::theme::Theme::current().path
        );
    }
    let c = footer.chars().position(|ch| ch == 'c').unwrap() as u16;
    app.handle_input(&click(c, 16));
    let (_, text) = draw(&mut app, 120, 18);
    assert!(
        text.contains("▸ tmp") && text.contains("Expand project"),
        "{text}"
    );
    app.handle_input(&click(c, 16));
    assert!(draw(&mut app, 120, 18).1.contains("▾ tmp"));
}

#[test]
fn active_live_thread_is_revealed_and_stays_visible_on_resize() {
    let mut app = test_app_with_agent();
    for i in 1..=8 {
        let mut agent = test_agent_view(Some(&format!("live-{i}")), "/tmp".into());
        agent.session.id = AgentId(i);
        agent.last_active_at = None;
        app.agents.insert(AgentId(i), agent);
    }
    open(&mut app, History::default());
    draw(&mut app, 120, 18);
    dispatch(Action::FocusProjectThread(AgentId(8)), &mut app);
    for height in [18, 7, 5, 18] {
        let (_, text) = draw(&mut app, 120, height);
        assert!(text.contains("live-8"), "{text}");
        assert!(text.matches("session ").count() <= 5);
    }
}

#[test]
fn refresh_and_rapid_edits_preserve_click_order_and_session_ids() {
    use crate::app::actions::TaskResult;

    let mut app = test_app_with_agent();
    open(&mut app, many_chats());
    draw(&mut app, 120, 18);
    dispatch(Action::RefreshProjects, &mut app);
    for event in [click(29, 4), click(26, 5)] {
        let edit = action(&mut app, event);
        assert!(dispatch(edit, &mut app).is_empty());
    }
    let loaded = TaskResult::ProjectsLoaded(Ok(many_chats()));
    let effects = dispatch(Action::TaskComplete(loaded), &mut app);
    assert!(matches!(effects.as_slice(),
        [Effect::SaveProjectEdit(Edit::Thread(id))] if id == "tmp-01"));
    let mut prefs = Preferences::default();
    prefs.threads.insert("tmp-01".into());
    let saved = TaskResult::ProjectEditSaved(Ok(prefs));
    let effects = dispatch(Action::TaskComplete(saved), &mut app);
    assert!(matches!(effects.as_slice(),
        [Effect::SaveProjectEdit(Edit::ThreadVisibility(id))] if id == "tmp-02"));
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
    let (_, pending) = draw(&mut app, 128, 18);
    assert!(pending.contains("Open chat") && !pending.contains("preserve"));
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
    let (_, pending) = draw(&mut app, 128, 18);
    assert!(pending.contains("Pin chat (p)") && !pending.contains("preserve"));
    assert!(!pending.contains("Pin chat above projects"));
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
        if matches!(event, Event::FocusLost) {
            assert!(app.projects.target().is_none());
        }
    }
}

#[test]
fn sidebar_tooltips_follow_the_button_cells_without_moving_selection() {
    let mut app = test_app_with_agent();
    open(&mut app, many_chats());
    draw(&mut app, 128, 18);
    let selected = app.projects.selected;
    for (x, y, hint) in [
        (26, 0, "Refresh history"),
        (29, 0, "Close sidebar"),
        (1, 2, "Collapse project"),
        (22, 2, "New chat in project"),
        (25, 2, "Hide project"),
        (30, 2, "Pin project above others"),
        (1, 7, "More chats"),
        (2, 16, "New chat in project"),
    ] {
        app.handle_input(&mouse(MouseEventKind::Moved, x, y));
        let (_, pending) = draw(&mut app, 128, 18);
        assert!(!pending.contains('┌'));
        assert!(app.tooltips.reveal(app.tooltips.deadline().unwrap()));
        let (_, shown) = draw(&mut app, 128, 18);
        assert!(
            shown
                .lines()
                .any(|line| line.contains(&format!("│ {hint}"))),
            "{shown}"
        );
        assert_eq!(app.projects.selected, selected);
    }
    assert!(matches!(action(&mut app, click(2, 16)),
        Action::NewProjectChat(root) if root == PathBuf::from("/tmp")));
}

#[test]
fn scroll_dismisses_the_hide_tooltip_and_retargets_the_click() {
    let mut app = test_app_with_agent();
    open(&mut app, many_chats());
    draw(&mut app, 128, 18);
    app.handle_input(&mouse(MouseEventKind::Moved, 25, 4));
    let at = app.tooltips.deadline().unwrap();
    app.handle_input(&mouse(MouseEventKind::Moved, 27, 4));
    assert_eq!(app.tooltips.deadline(), Some(at));
    assert!(app.tooltips.reveal(at));
    let (_, shown) = draw(&mut app, 128, 18);
    assert!(shown.contains("│ Hide chat") && shown.contains("Restore it from Hidden."));
    app.handle_input(&mouse(MouseEventKind::ScrollDown, 27, 4));
    let (_, scrolled) = draw(&mut app, 128, 18);
    assert!(!scrolled.contains("Restore it from Hidden."));
    assert!(app.tooltips.deadline().is_none());
    assert!(matches!(action(&mut app, click(27, 4)),
        Action::EditProjectList(Edit::ThreadVisibility(id)) if id == "tmp-04"));
}
