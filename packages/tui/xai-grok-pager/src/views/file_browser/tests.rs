//! Purpose: Verify lazy tree reads, preview ownership, and terminal-size changes.

use std::time::{Duration, Instant};

use super::*;

fn wait_for_reads(browser: &mut FileBrowserState) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !browser.pending_directories.is_empty() || browser.preview_pending {
        browser.poll();
        assert!(Instant::now() < deadline, "browser read timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, crossterm::event::KeyModifiers::NONE)
}

#[test]
fn nested_directories_expand_lazily_and_close_without_a_file_write() {
    let root = tempfile::tempdir().unwrap();
    let nested = root.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    let file = nested.join("hello.rs");
    let content = "fn main() { println!(\"hello\"); }\n";
    std::fs::write(&file, content).unwrap();
    let mut browser = FileBrowserState::new(root.path()).unwrap();
    wait_for_reads(&mut browser);
    assert_eq!(browser.rows.len(), 2);
    assert!(!browser.directories.contains_key(&nested));
    browser.select(1);
    browser.handle_key(&key(KeyCode::Enter));
    wait_for_reads(&mut browser);
    assert_eq!(browser.rows.len(), 3);
    browser.select(2);
    browser.handle_key(&key(KeyCode::Enter));
    wait_for_reads(&mut browser);
    assert_eq!(browser.preview_path, Some(file.clone()));
    assert!(browser.preview.is_some());
    assert!(
        matches!(browser.handle_key(&key(KeyCode::Char('o'))), BrowserAction::OpenDefault(path) if path == file)
    );
    assert!(matches!(
        browser.handle_key(&key(KeyCode::Esc)),
        BrowserAction::Close
    ));
    assert_eq!(std::fs::read_to_string(file).unwrap(), content);
}

#[test]
fn stale_preview_results_do_not_replace_the_current_file() {
    let root = tempfile::tempdir().unwrap();
    let first = root.path().join("first.txt");
    let last = root.path().join("last.txt");
    std::fs::write(&first, "first").unwrap();
    std::fs::write(&last, "last").unwrap();
    let mut browser = FileBrowserState::new(root.path()).unwrap();
    browser.open_preview(&first);
    browser.open_preview(&last);
    wait_for_reads(&mut browser);
    assert_eq!(browser.preview.as_ref().unwrap().path, last);
}

#[test]
fn small_frames_and_resize_clear_invisible_mouse_targets() {
    let root = tempfile::tempdir().unwrap();
    let mut browser = FileBrowserState::new(root.path()).unwrap();
    for (width, height) in [(100, 24), (40, 15), (8, 5), (1, 1), (0, 0)] {
        let area = Rect::new(3, 2, width, height);
        let mut buf = Buffer::empty(area);
        browser.render(&mut buf, area);
        for hit in [
            browser.hits.tree,
            browser.hits.preview,
            browser.hits.open,
            browser.footer.close,
        ] {
            if hit.area() > 0 {
                assert_eq!(hit.intersection(area), hit);
            }
        }
    }
    assert_eq!(browser.hits.open, Rect::default());
}

/*
Purpose: Verify that the Layout button reacts across its full width.
Input: Mouse moves from the Close button to the last cell of the Layout button.
Output: Only the button under the pointer has the hover style.
*/
#[test]
fn layout_button_uses_the_same_hover_style_as_close() {
    let root = tempfile::tempdir().unwrap();
    let mut browser = FileBrowserState::new(root.path()).unwrap();
    let area = Rect::new(0, 0, 80, 20);
    let mut buf = Buffer::empty(area);
    browser.render(&mut buf, area);
    let layout = browser.footer.layout;
    let close = browser.footer.close;
    let normal = buf[(layout.x, layout.y)].style();

    browser.handle_mouse(MouseEventKind::Moved, close.x, close.y);
    browser.render(&mut buf, area);
    let hovered = buf[(close.x, close.y)].style();
    assert_ne!(hovered, normal);

    browser.handle_mouse(MouseEventKind::Moved, layout.right() - 1, layout.y);
    browser.render(&mut buf, area);
    assert_eq!(buf[(layout.x, layout.y)].style(), hovered);
    assert_eq!(buf[(close.x, close.y)].style(), normal);
}

/*
Purpose: Verify that a small terminal keeps the popup reachable.
Input: A click, pointer moves across the border, and a terminal resize.
Output: The popup stays inside the browser and closes when its target disappears.
*/
#[test]
fn layout_picker_stays_inside_a_small_browser_and_closes_on_exit_or_resize() {
    let root = tempfile::tempdir().unwrap();
    let mut browser = FileBrowserState::new(root.path()).unwrap();
    let area = Rect::new(8, 5, layout_picker::LayoutPicker::MIN_WIDTH, 5);
    let mut buf = Buffer::empty(area);
    browser.render(&mut buf, area);
    let button = browser.footer.layout;
    browser.handle_mouse(MouseEventKind::Down(MouseButton::Left), button.x, button.y);
    browser.render(&mut buf, area);
    let popup = browser.footer.picker.unwrap().area;
    assert_eq!(popup.intersection(area), popup);
    assert_eq!(popup.bottom(), button.y);
    assert_eq!(browser.layout(), BrowserLayout::Full);
    browser.handle_mouse(MouseEventKind::Moved, popup.x, popup.y);
    assert!(browser.footer.picker.is_some());
    browser.handle_mouse(MouseEventKind::Moved, area.x, area.y);
    assert!(browser.footer.picker.is_none());
    browser.handle_mouse(MouseEventKind::Moved, button.x, button.y);
    browser.render(&mut buf, Rect::new(area.x, area.y, 8, 5));
    assert!(browser.footer.picker.is_none());
    assert!(browser.footer.layout.is_empty());
}

#[test]
fn preview_errors_leave_native_open_available() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("binary.dat");
    std::fs::write(&path, [0, 1]).unwrap();
    let mut browser = FileBrowserState::new(root.path()).unwrap();
    browser.open_preview(&path);
    browser.focus = Focus::Preview;
    wait_for_reads(&mut browser);
    assert!(browser.preview_notice.as_ref().unwrap().contains("Binary"));
    assert!(
        matches!(browser.handle_key(&key(KeyCode::Char('o'))), BrowserAction::OpenDefault(file) if file == path)
    );
}

#[test]
fn editor_choice_uses_the_selected_file_even_when_another_preview_is_open() {
    let root = tempfile::tempdir().unwrap();
    let first = root.path().join("first.txt");
    let second = root.path().join("second.txt");
    std::fs::write(&first, "first").unwrap();
    std::fs::write(&second, "second").unwrap();
    let mut browser = FileBrowserState::new(root.path()).unwrap();
    browser.open_preview(&first);
    wait_for_reads(&mut browser);
    browser.focus = Focus::Tree;
    let index = browser
        .rows
        .iter()
        .position(|row| row.entry.path == second)
        .unwrap();
    browser.select(index);
    browser.handle_key(&key(KeyCode::Char('e')));
    let action = browser.handle_key(&key(KeyCode::Enter));
    assert!(
        matches!(action, BrowserAction::Edit { path, editor: Editor::Neovim } if path == second)
    );
}

/*
Purpose: Keep Vim command keys out of the host Escape shortcut.
Input: Escape and d events while the child terminal has focus.
Output: The child receives both bytes and the host requests no debug action.
*/
#[cfg(unix)]
#[test]
fn focused_editor_receives_escape_then_d_without_the_host_debug_action() {
    use crate::actions::ActionRegistry;
    use crate::app::app_view::InputOutcome;

    let root = tempfile::tempdir().unwrap();
    let mut agent = crate::test_util::make_agent_view(None, root.path().to_str().unwrap());
    agent.file_browser = Some(browser_with_terminal(
        root.path(),
        "stty raw -echo; printf ready > ready; dd bs=1 count=2 of=keys 2>/dev/null",
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !root.path().join("ready").exists() {
        assert!(Instant::now() < deadline, "child did not enter raw mode");
        std::thread::sleep(Duration::from_millis(5));
    }
    let registry = ActionRegistry::defaults();
    for code in [KeyCode::Esc, KeyCode::Char('d')] {
        assert!(matches!(
            agent.handle_input(&Event::Key(key(code)), &registry),
            InputOutcome::Changed
        ));
    }
    while agent.file_browser.as_ref().unwrap().has_editor() {
        agent.poll_file_browser();
        assert!(Instant::now() < deadline, "child did not receive both keys");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(std::fs::read(root.path().join("keys")).unwrap(), b"\x1bd");
}

/*
Purpose: Verify that a hidden session cannot block its editor output queue.
Input: Inactive root sessions and child sessions on each host screen.
Output: Each child writes more than the queue capacity and exits without a screen switch.
*/
#[cfg(unix)]
#[test]
fn inactive_editors_drain_output_and_exit_on_every_host_screen() {
    use crate::app::agent::AgentId;
    use crate::app::app_view::{ActiveView, TickDemand, tests::test_app};

    for active_view in [
        ActiveView::Welcome,
        ActiveView::AgentDashboard,
        ActiveView::Agent(AgentId(1)),
    ] {
        for is_child in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let cwd = root.path().to_str().unwrap();
            let mut owner = crate::test_util::make_agent_view(None, cwd);
            owner.file_browser = Some(browser_with_terminal(
                root.path(),
                "dd if=/dev/zero bs=4096 count=128 2>/dev/null; printf complete > done",
            ));
            let mut app = test_app();
            if is_child {
                let mut parent = crate::test_util::make_agent_view(None, cwd);
                parent
                    .subagent_views
                    .insert("child".into(), Box::new(owner));
                app.agents.insert(AgentId(0), parent);
            } else {
                app.agents.insert(AgentId(0), owner);
            }
            let mut other = crate::test_util::make_agent_view(None, cwd);
            other.session.id = AgentId(1);
            app.agents.insert(AgentId(1), other);
            app.active_view = active_view;
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                assert_eq!(app.tick_demand(), TickDemand::Fast);
                app.tick();
                let parent = app.agents.get(&AgentId(0)).unwrap();
                let owner = if is_child {
                    parent.subagent_views.get("child").unwrap().as_ref()
                } else {
                    parent
                };
                if !owner.file_browser.as_ref().unwrap().has_editor() {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "inactive editor stalled on {active_view:?}, is_child={is_child}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(
                std::fs::read_to_string(root.path().join("done")).unwrap(),
                "complete"
            );
        }
    }
}

/*
Purpose: Attach a real PTY child to the browser without an external editor dependency.
Input: The test directory and the shell program.
Output: A browser whose preview gives input to the PTY child.
*/
#[cfg(unix)]
fn browser_with_terminal(root: &Path, script: &str) -> FileBrowserState {
    use std::ffi::OsStr;

    let path = root.join("source.txt");
    std::fs::write(&path, "source\n").unwrap();
    let mut browser = FileBrowserState::new(root).unwrap();
    wait_for_reads(&mut browser);
    browser.editor = Some(EditorPane {
        terminal: TerminalPane::spawn(
            "/bin/sh",
            &[OsStr::new("-c"), OsStr::new(script)],
            root,
            80,
            20,
        )
        .unwrap(),
        path,
        editor: Editor::Neovim,
    });
    browser.focus = Focus::Preview;
    browser
}

fn frame(browser: &mut FileBrowserState, width: u16) -> String {
    let area = Rect::new(0, 0, width, 22);
    let mut buf = Buffer::empty(area);
    browser.render(&mut buf, area);
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn click_control(browser: &mut FileBrowserState, key: char) {
    let rect = browser
        .hits
        .controls
        .iter()
        .find(|(_, k)| *k == key)
        .unwrap()
        .0;
    browser.handle_mouse(MouseEventKind::Down(MouseButton::Left), rect.x, rect.y);
}

#[test]
fn collapsing_the_tree_preserves_the_file_and_skips_hidden_focus_targets() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file.rs");
    std::fs::write(&path, "fn main() {}").unwrap();
    let mut browser = FileBrowserState::new(root.path()).unwrap();
    wait_for_reads(&mut browser);
    browser.select(1);
    browser.open_preview(&path);
    wait_for_reads(&mut browser);
    for width in [100, 40] {
        assert!(frame(&mut browser, width).contains("[Hide tree]"));
        click_control(&mut browser, 'T');
        assert!(frame(&mut browser, width).contains("[Show tree]"));
        assert!(browser.hits.tree.is_empty());
        assert_eq!(browser.hits.preview.width, width - 2);
        for code in [KeyCode::Tab, KeyCode::BackTab] {
            assert!(matches!(
                browser.handle_key(&key(code)),
                BrowserAction::FocusPrompt
            ));
            browser.focus_first_pane();
            assert_eq!(browser.focus, Focus::Preview);
        }
        browser.handle_key(&key(KeyCode::Char('T')));
        assert!(frame(&mut browser, width).contains("[Hide tree]"));
        assert!(!browser.hits.tree.is_empty());
        assert_eq!(browser.focus, Focus::Tree);
        assert_eq!(browser.rows[browser.selected].entry.path, path);
        assert_eq!(browser.preview.as_ref().unwrap().path, path);
    }
    browser.handle_key(&key(KeyCode::Enter));
    assert!(frame(&mut browser, 40).contains("[Show tree]"));
    click_control(&mut browser, 'T');
    assert!(frame(&mut browser, 40).contains("[Hide tree]"));
    assert_eq!(browser.focus, Focus::Tree);
}

fn review_hunk(
    id: &str,
    path: &str,
    start: usize,
    old: &str,
    new: &str,
) -> xai_grok_shell::extensions::hunk_tracker::ReviewHunk {
    serde_json::from_value(serde_json::json!({
        "id": id, "path": path, "lineInfo": {
            "oldStart": start.max(1), "newStart": start,
            "oldCount": old.lines().count(), "newCount": new.lines().count()
        }, "oldText": old, "newText": new
    }))
    .unwrap()
}

#[test]
fn copilot_keeps_the_open_file_and_reviews_inline_in_wide_and_narrow_panes() {
    for width in [42, 120] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("work.rs");
        std::fs::write(&path, "before\nnew\nafter\n").unwrap();
        let mut browser = FileBrowserState::new(root.path()).unwrap();
        browser.open_preview(&path);
        browser.focus = Focus::Preview;
        wait_for_reads(&mut browser);
        frame(&mut browser, width);
        click_control(&mut browser, 'C');
        assert!(browser.copilot());
        assert_eq!(
            browser.layout(),
            if width == 120 {
                BrowserLayout::Left
            } else {
                BrowserLayout::Full
            }
        );
        let deleted = review_hunk("d", "nested/deleted.rs", 0, "gone\n", "");
        let changed = review_hunk("w", "work.rs", 2, "old\n", "new\n");
        let hunks = vec![deleted.clone(), changed.clone()];
        browser.set_review_hunks(hunks.clone());
        wait_for_reads(&mut browser);
        let text = frame(&mut browser, width);
        assert_eq!(browser.preview_path.as_ref(), Some(&path));
        assert_eq!(browser.hits.preview.right(), width - 1);
        for label in ["[Keep]", "[Reject]", "[✓]", "[×]"] {
            assert!(!text.contains(label), "{label}: {text}");
        }
        for label in [
            "before",
            "− old",
            "+ new",
            "after",
            "[Keep hunk]",
            "[Reject hunk]",
        ] {
            assert!(text.contains(label), "{label}: {text}");
        }
        click_control(&mut browser, 'S');
        frame(&mut browser, width);
        click_control(&mut browser, 'X');
        assert_eq!(
            browser.review.confirm.as_ref().unwrap().hunks,
            [changed.clone()]
        );
        assert!(frame(&mut browser, width).contains("Reject 1"));
        click_control(&mut browser, 'n');
        browser.handle_key(&key(KeyCode::Char('S')));
        browser.handle_key(&key(KeyCode::Char('X')));
        assert_eq!(browser.review.confirm.as_ref().unwrap().hunks, hunks);
        browser.handle_key(&key(KeyCode::Esc));
        browser.handle_key(&key(KeyCode::Char(']')));
        wait_for_reads(&mut browser);
        assert!(frame(&mut browser, width).contains("− gone"));
        assert!(
            browser
                .rows
                .iter()
                .any(|r| r.entry.path.ends_with("nested/deleted.rs"))
        );
        browser.handle_key(&key(KeyCode::Char('[')));
        wait_for_reads(&mut browser);
        assert_eq!(browser.preview_path.as_ref(), Some(&path));
        browser.handle_key(&key(KeyCode::Char('C')));
        assert_eq!(browser.layout(), BrowserLayout::Full);
        assert!(!frame(&mut browser, width).contains("− old"));
    }
}

#[test]
fn files_wrap_pan_scrollbar_and_markdown_eye_use_the_same_bounded_preview() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("README.MD");
    let long = format!("{}END", "ab界 ".repeat(30));
    std::fs::write(
        &path,
        format!("# Heading\n{long}\n\n| A | B |\n|---|---|\n| x | y |\n"),
    )
    .unwrap();
    let mut browser = FileBrowserState::new(root.path()).unwrap();
    browser.open_preview(&path);
    browser.focus = Focus::Preview;
    wait_for_reads(&mut browser);
    for width in [42, 110] {
        let text = frame(&mut browser, width);
        assert!(
            text.contains("[👁 Preview]") && text.contains("# Heading"),
            "{text}"
        );
        let p = browser.hits.preview;
        browser.handle_mouse(MouseEventKind::ScrollRight, p.x, p.y);
        assert_eq!(browser.horizontal, 4);
        let track = browser.hits.horizontal;
        browser.handle_mouse(MouseEventKind::Down(MouseButton::Left), track.x, track.y);
        browser.handle_mouse(
            MouseEventKind::Drag(MouseButton::Left),
            track.right() - 1,
            track.y,
        );
        browser.handle_mouse(
            MouseEventKind::Up(MouseButton::Left),
            track.right() - 1,
            track.y,
        );
        let panned = frame(&mut browser, width);
        assert!(
            panned.contains("END"),
            "{panned} offset {} of {}",
            browser.horizontal,
            browser.max_horizontal()
        );
        click_control(&mut browser, 'W');
        let wrapped = frame(&mut browser, width);
        assert!(
            wrapped.contains("END") && wrapped.contains("# Heading"),
            "{wrapped}"
        );
        assert_eq!(browser.hits.horizontal.width, 0);
        browser.handle_key(&key(KeyCode::Char('W')));
        frame(&mut browser, width);
        click_control(&mut browser, 'M');
        let markdown = frame(&mut browser, width);
        assert!(
            markdown.contains("Heading") && !markdown.contains("# Heading"),
            "{markdown}"
        );
        browser.handle_key(&key(KeyCode::Char('M')));
    }
    let other = root.path().join("plain.txt");
    std::fs::write(&other, "plain").unwrap();
    browser.open_preview(&other);
    wait_for_reads(&mut browser);
    frame(&mut browser, 100);
    assert!(!browser.hits.controls.iter().any(|(_, key)| *key == 'M'));
}

#[tokio::test]
async fn files_reviews_through_the_session_channel_and_refreshes_after_a_stale_decision() {
    use agent_client_protocol as acp;
    use xai_acp_lib::AcpAgentMessage;
    use xai_grok_shell::extensions::hunk_tracker::{REVIEW_METHOD, ReviewRequest};
    let root = tempfile::tempdir().unwrap();
    let first = review_hunk("first", "work", 1, "old\n", "new\n");
    let hunk = review_hunk("second", "work", 3, "before\n", "after\n");
    std::fs::write(root.path().join("work"), "new\ncontext\nafter\n").unwrap();
    let mut browser = FileBrowserState::new(root.path()).unwrap();
    frame(&mut browser, 100);
    click_control(&mut browser, 'C');
    let sid = acp::SessionId::new("session");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    for (index, payload) in [
        serde_json::json!({"result": [first, hunk]}),
        serde_json::json!({"result": null, "error": "stale edit"}),
        serde_json::json!({"result": []}),
    ]
    .into_iter()
    .enumerate()
    {
        if index == 1 {
            wait_for_reads(&mut browser);
            browser.review.scope = review::Scope::All;
            let text = frame(&mut browser, 35);
            assert_eq!(browser.review.selected, Some(0));
            let y = text
                .lines()
                .position(|line| line.contains("+ after"))
                .unwrap() as u16;
            let x = browser.hits.preview.right() - 1;
            browser.handle_mouse(MouseEventKind::Moved, x, y);
            frame(&mut browser, 35);
            browser.handle_mouse(MouseEventKind::Down(MouseButton::Left), x, y);
            browser.handle_mouse(MouseEventKind::Up(MouseButton::Left), x, y);
            assert!(browser.review.scope == review::Scope::All);
        }
        browser.poll_review(Some(&sid), &tx, true);
        let AcpAgentMessage::ExtMethod(args) = rx.recv().await.unwrap() else {
            panic!("expected a review request");
        };
        assert_eq!(args.method.as_ref(), REVIEW_METHOD);
        let request: ReviewRequest = serde_json::from_str(args.params.get()).unwrap();
        assert_eq!(request.session_id, sid);
        if index == 1 {
            let decision = request.decision.unwrap();
            assert_eq!(decision.action, ReviewAction::Keep);
            assert_eq!(decision.hunks, [hunk.clone()]);
        } else {
            assert!(request.decision.is_none());
        }
        args.response_tx
            .send(Ok(acp::ExtResponse::new(
                serde_json::value::to_raw_value(&payload).unwrap().into(),
            )))
            .unwrap();
        tokio::task::yield_now().await;
        assert!(browser.poll_review(Some(&sid), &tx, true));
    }
    assert!(browser.review.hunks.is_empty());
    assert_eq!(browser.review.message.as_deref(), Some("stale edit"));
}

#[test]
fn shift_wheel_reaches_files_through_app_input_and_leaves_the_draft_alone() {
    use crate::app::agent::AgentId;
    use crate::app::app_view::{ActiveView, tests::test_app};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("long");
    std::fs::write(&path, "a".repeat(150)).unwrap();
    let mut agent = crate::test_util::make_agent_view(None, root.path().to_str().unwrap());
    agent.prompt.set_text("draft");
    agent.open_file_browser();
    let browser = agent.file_browser.as_mut().unwrap();
    browser.open_preview(&path);
    wait_for_reads(browser);
    frame(browser, 120);
    let point = browser.hits.preview;
    let mut app = test_app();
    app.active_view = ActiveView::Agent(AgentId(0));
    app.agents.insert(AgentId(0), agent);
    for kind in [MouseEventKind::ScrollDown, MouseEventKind::ScrollRight] {
        app.handle_input(&Event::Mouse(MouseEvent {
            kind,
            column: point.x,
            row: point.y,
            modifiers: KeyModifiers::SHIFT,
        }));
    }
    let agent = &app.agents[&AgentId(0)];
    assert_eq!(agent.file_browser.as_ref().unwrap().horizontal, 8);
    assert_eq!(agent.prompt.text(), "draft");
}

#[test]
fn hover_follows_a_scrolled_hunk_and_expires_when_the_diff_refreshes() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("work.md");
    let added = "added\n".repeat(35);
    std::fs::write(&path, format!("{added}context\nnext\n")).unwrap();
    let mut browser = FileBrowserState::new(root.path()).unwrap();
    frame(&mut browser, 100);
    click_control(&mut browser, 'C');
    let next = review_hunk("next", "work.md", 37, "old\n", "next\n");
    browser.set_review_hunks(vec![
        review_hunk("long", "work.md", 1, "", &added),
        next.clone(),
    ]);
    wait_for_reads(&mut browser);
    frame(&mut browser, 90);
    let (x, y) = (browser.hits.preview.x + 7, browser.hits.preview.y);
    browser.handle_mouse(MouseEventKind::Moved, x, y);
    assert!(frame(&mut browser, 90).contains("Keep this change"));
    browser.handle_scroll(8, x, y);
    frame(&mut browser, 90);
    assert!(browser.preview.as_ref().unwrap().list_state.scroll_offset() > 0);
    assert_eq!(
        browser.hits.hover_action.unwrap().1,
        HunkAction {
            index: 0,
            action: ReviewAction::Keep
        }
    );

    click_control(&mut browser, 'M');
    browser.handle_mouse(MouseEventKind::Moved, x, y);
    frame(&mut browser, 90);
    assert!(browser.hits.hover_action.is_none());
    click_control(&mut browser, 'M');
    browser.handle_mouse(MouseEventKind::Moved, x, y);
    frame(&mut browser, 90);
    assert!(browser.hits.hover_action.is_some());
    browser.set_review_hunks(vec![next]);
    browser.handle_mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    browser.handle_mouse(MouseEventKind::Up(MouseButton::Left), x, y);
    assert!(!browser.review_request_pending());
    wait_for_reads(&mut browser);
    frame(&mut browser, 90);
    browser.handle_key(&key(KeyCode::Char('K')));
    assert!(browser.review_request_pending());
}

#[test]
fn hover_tracks_the_pointer_and_only_a_click_on_the_same_change_decides() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("work"), "context\nnew\n").unwrap();
    let change = review_hunk("edit", "work", 2, "old\n", "new\n");
    let mut browser = FileBrowserState::new(root.path()).unwrap();
    frame(&mut browser, 100);
    click_control(&mut browser, 'C');
    browser.set_review_hunks(vec![change]);
    wait_for_reads(&mut browser);
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    for width in [110, 35] {
        let screen = frame(&mut browser, width);
        let area = browser.hits.preview;
        let red = screen
            .lines()
            .position(|line| line.contains("− old"))
            .unwrap() as u16;
        let bounds = browser.hits.area;
        let mut cells = Buffer::empty(bounds);
        browser.render(&mut cells, bounds);
        let theme = crate::theme::Theme::current();
        // The selected row has its own background. Its neighbor retains the diff tint.
        assert!(
            cells[(area.right() - 1, red)].bg == theme.diff_delete_bg
                || cells[(area.right() - 1, red + 1)].bg == theme.diff_insert_bg
        );
        for (y, action, label) in [
            (red, ReviewAction::Reject, "[Reject]"),
            (red + 1, ReviewAction::Keep, "[Keep]"),
        ] {
            for x in [area.x, area.x + area.width / 2, area.right() - 1] {
                browser.handle_mouse(MouseEventKind::Moved, x, y);
                let screen = frame(&mut browser, width);
                let (badge, target) = browser.hits.hover_action.unwrap();
                assert_eq!(target, HunkAction { index: 0, action });
                assert!(badge.contains((x, y).into()));
                assert_eq!(badge.intersection(area), badge);
                let shown: String = screen
                    .lines()
                    .nth(y as usize)
                    .unwrap()
                    .chars()
                    .skip(usize::from(badge.x))
                    .take(usize::from(badge.width))
                    .collect();
                assert_eq!(shown, label);
            }
        }
        let x = area.x + 8;
        for y in [red - 1, red + 2] {
            browser.handle_mouse(MouseEventKind::Moved, x, y);
            frame(&mut browser, width);
            assert!(browser.hits.hover_action.is_none());
            browser.handle_mouse(down, x, y);
            browser.handle_mouse(up, x, y);
        }
        browser.handle_mouse(MouseEventKind::Moved, x, red);
        frame(&mut browser, width);
        browser.handle_mouse(down, x, red);
        browser.handle_mouse(MouseEventKind::Drag(MouseButton::Left), x + 3, red);
        frame(&mut browser, width);
        browser.handle_mouse(up, x, red);
        assert!(!browser.review_request_pending());
    }
    let area = browser.hits.preview;
    let x = area.x + 8;
    browser.clear_pointer();
    let screen = frame(&mut browser, 35);
    let y = screen
        .lines()
        .position(|line| line.contains("− old"))
        .unwrap() as u16;
    browser.handle_mouse(MouseEventKind::Moved, x, y);
    frame(&mut browser, 35);
    browser.handle_mouse(down, x, y);
    browser.set_review_hunks(vec![review_hunk(
        "replacement",
        "work",
        2,
        "before\n",
        "new\n",
    )]);
    wait_for_reads(&mut browser);
    frame(&mut browser, 35);
    browser.handle_mouse(up, x, y);
    assert!(!browser.review_request_pending());
}

#[test]
fn copilot_navigation_scrolls_to_distant_hunks_and_wraps_their_source_rows() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    let long = format!("{}TAIL", "value ".repeat(40));
    std::fs::write(&path, format!("first\n{}{long}\n", "middle\n".repeat(100))).unwrap();
    let mut browser = FileBrowserState::new(root.path()).unwrap();
    frame(&mut browser, 100);
    click_control(&mut browser, 'C');
    browser.set_review_hunks(vec![
        review_hunk("first", "file", 1, "before\n", "first\n"),
        review_hunk("last", "file", 102, "previous\n", &format!("{long}\n")),
    ]);
    wait_for_reads(&mut browser);
    assert!(frame(&mut browser, 42).contains("− before"));
    click_control(&mut browser, ']');
    assert!(frame(&mut browser, 42).contains("− previous"));
    click_control(&mut browser, 'W');
    let text = frame(&mut browser, 42);
    assert!(text.contains("TAIL"), "{text}");
    let y = text.lines().position(|line| line.contains("TAIL")).unwrap() as u16;
    let x = browser.hits.preview.x + 9;
    browser.handle_mouse(MouseEventKind::Moved, x, y);
    frame(&mut browser, 42);
    assert_eq!(
        browser.hits.hover_action.unwrap().1,
        HunkAction {
            index: 1,
            action: ReviewAction::Keep
        }
    );
    let bar = browser
        .preview
        .as_ref()
        .unwrap()
        .list_state
        .scrollbar_area()
        .unwrap();
    browser.handle_mouse(MouseEventKind::Moved, bar.x, y);
    frame(&mut browser, 42);
    assert!(browser.hits.hover_action.is_none());
}

#[tokio::test]
async fn review_buttons_and_hover_clicks_target_one_creation_or_deletion() {
    use agent_client_protocol as acp;
    use xai_acp_lib::AcpAgentMessage;
    use xai_grok_shell::extensions::hunk_tracker::ReviewRequest;

    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("created"), "new\n").unwrap();
    let mut created = review_hunk("new", "created", 1, "", "new\n");
    created.old_text = None;
    created.line_info.old_start = 0;
    let deleted = review_hunk("old", "deleted", 0, "removed\n", "");
    let changes = vec![created.clone(), deleted.clone()];
    let sid = acp::SessionId::new("review");
    for hunk in [created, deleted] {
        for scope in [review::Scope::Hunk, review::Scope::File, review::Scope::All] {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut browser = FileBrowserState::new(root.path()).unwrap();
            frame(&mut browser, 120);
            click_control(&mut browser, 'C');
            browser.poll_review(Some(&sid), &tx, true);
            let Some(AcpAgentMessage::ExtMethod(args)) = rx.recv().await else {
                panic!("missing fetch")
            };
            let result = serde_json::json!({"result": changes});
            args.response_tx
                .send(Ok(acp::ExtResponse::new(
                    serde_json::value::to_raw_value(&result).unwrap().into(),
                )))
                .unwrap();
            tokio::task::yield_now().await;
            browser.poll_review(Some(&sid), &tx, true);
            browser.open_preview(&root.path().join(&hunk.path));
            wait_for_reads(&mut browser);
            frame(&mut browser, 120);
            let mut expected = ReviewAction::Reject;
            if scope == review::Scope::All {
                browser.review.scope = scope;
                let area = browser.hits.preview;
                let (x, y) = (area.x + 8, area.y);
                browser.handle_mouse(MouseEventKind::Moved, x, y);
                frame(&mut browser, 120);
                expected = if hunk.new_text.is_empty() {
                    ReviewAction::Reject
                } else {
                    ReviewAction::Keep
                };
                assert_eq!(browser.hits.hover_action.unwrap().1.action, expected);
                browser.handle_mouse(MouseEventKind::Down(MouseButton::Left), x, y);
                assert!(!browser.review_request_pending());
                frame(&mut browser, 120);
                browser.handle_mouse(MouseEventKind::Up(MouseButton::Left), x, y);
            } else if scope == review::Scope::File {
                click_control(&mut browser, 'S');
                frame(&mut browser, 120);
                click_control(&mut browser, 'X');
                frame(&mut browser, 120);
                click_control(&mut browser, 'y');
            } else {
                let button = if hunk.new_text.is_empty() {
                    expected = ReviewAction::Keep;
                    'K'
                } else {
                    'X'
                };
                click_control(&mut browser, button);
            }
            browser.poll_review(Some(&sid), &tx, true);
            let Some(AcpAgentMessage::ExtMethod(args)) = rx.recv().await else {
                panic!("missing decision")
            };
            let request: ReviewRequest = serde_json::from_str(args.params.get()).unwrap();
            let decision = request.decision.unwrap();
            assert_eq!(decision.action, expected);
            assert_eq!(decision.hunks, [hunk.clone()]);
        }
    }
}

#[test]
fn video_click_and_enter_open_the_default_player() {
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("Example clip.MOV");
    std::fs::write(&video, b"x").unwrap();
    let mut browser = FileBrowserState::new(dir.path()).unwrap();
    wait_for_reads(&mut browser);
    let area = Rect::new(0, 0, 120, 30);
    browser.render(&mut Buffer::empty(area), area);
    let tree = browser.hits.tree;
    let action = browser.handle_mouse(MouseEventKind::Down(MouseButton::Left), tree.x, tree.y + 1);
    assert!(matches!(action, BrowserAction::OpenDefault(path) if path == video));
    let action = browser.handle_key(&key(KeyCode::Enter));
    assert!(matches!(action, BrowserAction::OpenDefault(path) if path == video));
    assert!(!browser.preview_pending);
}
