//! Exercise PR workspace navigation, layout, and main-session questions.
use super::*;
use crate::app::app_view::InputOutcome;
use crate::views::pull_request::{
    github::{Item, Snapshot},
    header::{HeaderLine, Tone},
};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

fn snapshot() -> Snapshot {
    Snapshot {
        badge: "PR #8 · OPEN".into(),
        additions: 2,
        deletions: 0,
        byline: HeaderLine(vec![(Tone::Success, "OPEN".into())]),
        stats: HeaderLine::diff_stats(1, 2, 0),
        thread_status: HeaderLine::open_threads(Some(0)),
        checks: HeaderLine(vec![
            (Tone::Muted, "Checks · ".into()),
            (Tone::Success, "3 passed".into()),
        ]),
        url: "https://github.example/test/repo/pull/8".into(),
        title: "Fix resume".into(),
        head: "abc123".into(),
        overview: Item {
            label: "Overview".into(),
            location: "Description".into(),
            parts: vec!["Resume safely".into()],
        },
        files: vec![Item {
            label: "session.rs".into(),
            location: "session.rs · modified".into(),
            parts: vec!["@@ -1 +1 @@\n+first".into(), "@@ -9 +9 @@\n+second".into()],
        }],
        discussions: vec![],
    }
}

#[test]
fn old_fetch_cannot_replace_newer_or_dismissed_viewer() {
    let mut app = test_app_with_agent();
    let id = AgentId(0);
    let first = dispatch(Action::OpenPullRequest("8".into()), &mut app);
    let [Effect::FetchPullRequest { request_id, .. }] = first.as_slice() else {
        panic!()
    };
    let complete = || TaskResult::PullRequestLoaded {
        agent_id: id,
        request_id: *request_id,
        result: Ok(snapshot()),
    };
    dispatch(Action::OpenPullRequest("9".into()), &mut app);
    dispatch_task_result(complete(), &mut app);
    assert!(
        app.agents[&id]
            .pull_request
            .as_ref()
            .unwrap()
            .data
            .is_none()
    );
    dispatch(
        Action::PullRequestControl(crate::views::pull_request::summary::Control::Close),
        &mut app,
    );
    dispatch_task_result(complete(), &mut app);
    assert!(!app.agents[&id].pr_column_is_open());
}

#[test]
fn file_view_renders_selected_hunk_at_wide_and_narrow_widths() {
    use ratatui::{buffer::Buffer, layout::Rect};
    let mut viewer = crate::views::pull_request::Viewer::loading();
    viewer.data = Some(snapshot());
    viewer.key(&KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    viewer.key(&KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
    for width in [130, 64] {
        let area = Rect::new(0, 0, width, 26);
        let mut buf = Buffer::empty(area);
        viewer.render(&mut buf, area, &crate::theme::Theme::current());
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("session.rs"));
        assert!(text.contains("9 + second"), "{text}");
        assert!(!text.contains("first"));
        assert!(text.contains("[Layout: Right]"));
    }
}

fn agent_frame(app: &mut AppView) -> ratatui::buffer::Buffer {
    use ratatui::{buffer::Buffer, layout::Rect};
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    let area = Rect::new(0, 0, 132, 38);
    let mut buf = Buffer::empty(area);
    let registry = crate::actions::ActionRegistry::defaults();
    agent.draw(
        area,
        &mut buf,
        &registry,
        &mut crate::scrollback::render::ScratchBuffer::new(),
        None,
        false,
        crate::app::agent_view::BannerSlotParams {
            mouse_pos: app.last_mouse_pos,
            ..crate::app::agent_view::BannerSlotParams::none()
        },
        &crate::app::bundle::BundleState::default(),
        false,
        false,
        &mut vec![],
        crate::app::agent_view::AppRenderParams::default(),
    );
    buf
}

fn label_position(buf: &ratatui::buffer::Buffer, label: &str) -> (u16, u16) {
    label_position_from(buf, label, buf.area.y)
}

fn label_position_from(buf: &ratatui::buffer::Buffer, label: &str, first_y: u16) -> (u16, u16) {
    for y in first_y..buf.area.bottom() {
        let row: String = (buf.area.x..buf.area.right())
            .map(|x| buf[(x, y)].symbol())
            .collect();
        if let Some(byte) = row.find(label) {
            return (buf.area.x + row[..byte].chars().count() as u16, y);
        }
    }
    panic!("Missing {label} from frame");
}

#[test]
fn conversation_colors_diff_counts_and_statuses_at_wide_and_narrow_widths() {
    use ratatui::{buffer::Buffer, layout::Rect};
    let mut pr = snapshot();
    pr.additions = 50442;
    pr.deletions = 945;
    pr.stats = HeaderLine::diff_stats(52, pr.additions, pr.deletions);
    pr.thread_status = HeaderLine::open_threads(Some(11));
    pr.overview.parts[0] = "## Summary\n\nBody +123".into();
    assert!(pr.overview_context().contains("52 files · +50442 −945"));
    let mut viewer = crate::views::pull_request::Viewer::loading();
    viewer.data = Some(pr);
    let theme = crate::theme::Theme::current();
    for width in [130, 36] {
        let area = Rect::new(0, 0, width, 26);
        let mut frame = Buffer::empty(area);
        viewer.render(&mut frame, area, &theme);
        let header_y = label_position(&frame, "OPEN").1;
        for (label, color) in [
            ("+50442", theme.accent_success),
            ("−945", theme.accent_error),
            ("3 passed", theme.accent_success),
            ("threads", theme.warning),
            ("Body +123", theme.md_text),
        ] {
            let (x, y) = label_position_from(&frame, label, header_y);
            for offset in 0..label.chars().count() as u16 {
                assert_eq!(frame[(x + offset, y)].fg, color, "{label}");
            }
        }
    }
}

fn pointer_event(kind: MouseEventKind, (column, row): (u16, u16)) -> Event {
    Event::Mouse(MouseEvent {
        column,
        row,
        kind,
        modifiers: KeyModifiers::NONE,
    })
}

fn click_label(app: &mut AppView, label: &str) -> Action {
    let pos = label_position(&agent_frame(app), label);
    let event = pointer_event(MouseEventKind::Down(MouseButton::Left), pos);
    let InputOutcome::Action(action) = app.handle_input(&event) else {
        panic!("inactive {label}")
    };
    action
}

#[test]
fn close_during_fetch_caches_the_result_without_reopening_the_overlay() {
    use crate::views::pull_request::summary::{Control, Display};
    let mut app = test_app_with_agent();
    let id = AgentId(0);
    let effects = dispatch_send_prompt(&mut app, "/pr-view 8".into());
    let [Effect::FetchPullRequest { request_id, .. }] = effects.as_slice() else {
        panic!()
    };
    dispatch(Action::PullRequestControl(Control::Close), &mut app);
    dispatch_task_result(
        TaskResult::PullRequestLoaded {
            agent_id: id,
            request_id: *request_id,
            result: Ok(snapshot()),
        },
        &mut app,
    );
    let viewer = app.agents[&id].pull_request.as_ref().unwrap();
    assert!(viewer.summary.display == Display::Closed);
    assert!(viewer.data.is_some());
}

/// Purpose: Exercise the docked viewer through the card, keyboard, and composer.
/// Input: A PR snapshot with a discussion and two hunks. Output: A normal main-chat prompt.
#[test]
fn split_view_shares_the_main_chat_and_keeps_github_patches_read_only() {
    let mut app = test_app_with_agent();
    let id = AgentId(0);
    let mut pr = snapshot();
    pr.discussions.push(Item {
        label: "Approved · Looks good".into(),
        location: "@reviewer".into(),
        parts: vec!["Looks good to me".into()],
    });
    pr.discussions.push(Item {
        label: "Resolved · session.rs:9".into(),
        location: "src/session.rs:9".into(),
        parts: vec![format!(
            "{}Final inline reply",
            "Earlier reply\n\n".repeat(48)
        )],
    });
    let effects = dispatch_send_prompt(&mut app, "/pr 8".into());
    let [Effect::FetchPullRequest { request_id, .. }] = effects.as_slice() else {
        panic!("expected PR fetch")
    };
    dispatch_task_result(
        TaskResult::PullRequestLoaded {
            agent_id: id,
            request_id: *request_id,
            result: Ok(pr),
        },
        &mut app,
    );
    let agent = app.agents.get_mut(&id).unwrap();
    agent.prompt.append_text("Draft question");
    agent
        .scrollback
        .push_block(crate::scrollback::block::RenderBlock::system(
            "Main transcript",
        ));
    let frame = agent_frame(&mut app);
    let (chat_x, _) = label_position(&frame, "Main transcript");
    let (pr_x, description_y) = label_position(&frame, "Resume safely");
    assert!(chat_x < frame.area.width / 2 && pr_x >= frame.area.width / 2);
    assert!(label_position(&frame, "Looks good to me").1 > description_y);
    label_position(&frame, "Approved · @reviewer");
    app.agents
        .get_mut(&id)
        .unwrap()
        .handle_scroll(300, pr_x, description_y);
    let frame = agent_frame(&mut app);
    label_position(&frame, "Final inline reply");
    label_position(&frame, "Main transcript");
    let press = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    app.handle_input(&press(KeyCode::Tab));
    app.handle_input(&Event::Paste(" about this change".into()));
    assert_eq!(
        app.agents[&id].prompt.text(),
        "Draft question about this change"
    );
    app.handle_input(&press(KeyCode::Tab));
    app.handle_input(&press(KeyCode::Right));
    app.handle_input(&press(KeyCode::Char(']')));
    let frame = agent_frame(&mut app);
    label_position(&frame, "9 + second");
    for key in ['a', 'X', 'K'] {
        assert!(matches!(
            app.handle_input(&press(KeyCode::Char(key))),
            InputOutcome::Changed
        ));
    }
    app.handle_input(&press(KeyCode::Tab));
    app.handle_input(&Event::Paste("ignored in preview".into()));
    assert_eq!(
        app.agents[&id].prompt.text(),
        "Draft question about this change"
    );
    app.handle_input(&press(KeyCode::BackTab));
    app.handle_input(&press(KeyCode::Char('?')));
    let InputOutcome::Action(Action::SendPrompt(text)) = app.handle_input(&press(KeyCode::Enter))
    else {
        panic!("expected a prompt for the main session");
    };
    assert!(text.contains("Draft question about this change") && text.contains("+second"));
    assert!(text.contains("abc123") && !text.contains("+first"));
    let agent = &app.agents[&id];
    assert!(agent.active_modal.is_none());
    assert!(agent.file_browser.is_none() && agent.pr_column_is_open());
    app.handle_input(&press(KeyCode::Tab));
    let InputOutcome::Action(close) = app.handle_input(&press(KeyCode::Esc)) else {
        panic!("expected close")
    };
    dispatch(close, &mut app);
    assert!(!app.agents[&id].pr_column_is_open());
}

#[test]
fn split_command_keeps_the_main_prompt_available_during_fetch_and_refresh() {
    let mut app = test_app_with_agent();
    let id = AgentId(0);
    let effects = dispatch_send_prompt(&mut app, "/pr split".into());
    let [Effect::FetchPullRequest { request_id, .. }] = effects.as_slice() else {
        panic!("expected a fetch for the current branch");
    };
    label_position(&agent_frame(&mut app), "Loading pull request");
    let press = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    app.handle_input(&press(KeyCode::Tab));
    dispatch_task_result(
        TaskResult::PullRequestLoaded {
            agent_id: id,
            request_id: *request_id,
            result: Err("GitHub unavailable".into()),
        },
        &mut app,
    );
    label_position(&agent_frame(&mut app), "GitHub unavailable");
    let effects = dispatch_send_prompt(&mut app, "/pr refresh".into());
    let [Effect::FetchPullRequest { request_id, .. }] = effects.as_slice() else {
        panic!("expected refresh")
    };
    app.handle_input(&Event::Paste("Draft during refresh".into()));
    dispatch_task_result(
        TaskResult::PullRequestLoaded {
            agent_id: id,
            request_id: *request_id,
            result: Ok(snapshot()),
        },
        &mut app,
    );
    label_position(&agent_frame(&mut app), "Resume safely");
    assert_eq!(app.agents[&id].prompt.text(), "Draft during refresh");
    assert!(app.agents[&id].active_modal.is_none());
}

/// Purpose: Exercise the shared Layout control and divider from a dashboard session.
/// Input: Pointer events, layout shortcuts, and a draft. Output: One resizable PR pane.
#[test]
fn dashboard_pr_layout_picker_drag_and_restore_keep_the_main_draft() {
    use crate::views::pull_request::{Viewer, summary::Display};
    use ratatui::layout::Rect;
    let mut app = test_app_with_agent();
    let id = AgentId(0);
    let mut viewer = Viewer::loading();
    viewer.data = Some(snapshot());
    viewer.target = "8".into();
    let agent = app.agents.get_mut(&id).unwrap();
    agent.pull_request = Some(Box::new(viewer));
    agent.prompt.set_text("My draft");
    app.active_view = ActiveView::AgentDashboard;
    ensure_dashboard_state(&mut app);
    let dashboard = app.dashboard.as_mut().unwrap();
    dashboard.attached_agent = Some(id);
    dashboard.popup_outer_rect = Some(Rect::new(0, 0, 132, 38));
    for (choice, current, next) in [
        ("← Left", "Right", "Left"),
        ("Full", "Left", "Full"),
        ("↓ Bottom", "Full", "Bottom"),
        ("↑ Top", "Bottom", "Top"),
        ("Right →", "Top", "Right"),
    ] {
        let button = label_position(&agent_frame(&mut app), &format!("[Layout: {current}]"));
        app.handle_input(&pointer_event(MouseEventKind::Moved, button));
        let pos = label_position(&agent_frame(&mut app), choice);
        app.handle_input(&pointer_event(MouseEventKind::Down(MouseButton::Left), pos));
        label_position(&agent_frame(&mut app), &format!("[Layout: {next}]"));
        assert!(app.agents[&id].active_modal.is_none());
    }
    let frame = agent_frame(&mut app);
    let divider = label_position(&frame, "┋");
    let before = label_position(&frame, "Resume safely").0;
    app.handle_input(&pointer_event(
        MouseEventKind::Down(MouseButton::Left),
        divider,
    ));
    let end = (divider.0 - 10, divider.1);
    app.handle_input(&pointer_event(MouseEventKind::Drag(MouseButton::Left), end));
    app.handle_input(&pointer_event(MouseEventKind::Up(MouseButton::Left), end));
    assert!(label_position(&agent_frame(&mut app), "Resume safely").0 < before);
    app.handle_input(&Event::Key(KeyEvent::new(
        KeyCode::Char('L'),
        KeyModifiers::SHIFT,
    )));
    label_position(&agent_frame(&mut app), "[Layout: Bottom]");
    for (label, display) in [
        ("[-]", Display::Chip),
        ("[+]", Display::Column),
        ("[Close]", Display::Closed),
    ] {
        let action = click_label(&mut app, label);
        assert!(dispatch(action, &mut app).is_empty());
        assert!(
            app.agents[&id]
                .pull_request
                .as_ref()
                .unwrap()
                .summary
                .display
                == display
        );
    }
    assert!(dispatch(Action::OpenPullRequest(String::new()), &mut app).is_empty());
    label_position(&agent_frame(&mut app), "[Layout: Bottom]");
    let refresh = click_label(&mut app, "[Refresh]");
    let effects = dispatch(refresh, &mut app);
    assert!(
        matches!(effects.as_slice(), [Effect::FetchPullRequest {agent_id,target,..}] if *agent_id == id && target == "8")
    );
    assert_eq!(app.agents[&id].prompt.text(), "My draft");
}
