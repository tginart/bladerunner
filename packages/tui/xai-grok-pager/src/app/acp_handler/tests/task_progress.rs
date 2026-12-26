//! Purpose: Test the live progress route through the session handler.
//! Input: Synthetic ACP calls. Output: One local bar and no extra transcript rows.

use super::*;
use crate::actions::ActionRegistry;
use crate::app::actions::{Action, TaskResult};
use crate::app::agent_view::{AppRenderParams, BannerSlotParams};
use crate::app::bundle::BundleState;
use crate::app::dispatch::dispatch;
use crate::scrollback::render::ScratchBuffer;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{buffer::Buffer, layout::Rect};

fn render(agent: &mut AgentView, params: AppRenderParams<'_>) -> String {
    let area = Rect::new(0, 0, 100, 40);
    let mut buf = Buffer::empty(area);
    let _ = agent.draw(
        area,
        &mut buf,
        &ActionRegistry::defaults(),
        &mut ScratchBuffer::new(),
        None,
        false,
        BannerSlotParams::none(),
        &BundleState::default(),
        false,
        false,
        &mut Vec::new(),
        params,
    );
    buf.content().iter().map(|cell| cell.symbol()).collect()
}

fn send(app: &mut AppView, update: acp::SessionUpdate, replay: bool) {
    let (tx, _rx) = tokio::sync::oneshot::channel();
    let request = acp::SessionNotification::new(acp::SessionId::new("sess-1"), update)
        .meta(serde_json::json!({"isReplay": replay}).as_object().cloned());
    handle(
        AcpClientMessage::SessionNotification(xai_acp_lib::AcpArgs {
            request,
            response_tx: tx,
        }),
        app,
    );
}

fn report(percent: u8) -> acp::SessionUpdate {
    let raw = serde_json::json!({
        "type":"TaskProgress", "title":"Release", "percent":percent,
        "etaSeconds":90, "stopped":false
    });
    acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
        acp::ToolCallId::new("tc-2"),
        acp::ToolCallUpdateFields::new()
            .status(acp::ToolCallStatus::Completed)
            .raw_output(raw),
    ))
}

fn running_job(percent: u8) -> AppView {
    let mut app = make_app_with_agent("sess-1");
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    agent.session.start_turn(&mut agent.scrollback);
    agent.session.current_prompt_id = Some("p1".into());
    agent.task_progress.observe(&report(percent));
    app
}

fn assert_chip(app: &mut AppView, expected: &str) {
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    let chip = render(agent, AppRenderParams::default());
    assert!(chip.contains(expected), "{chip}");
}

#[test]
fn visible_eta_keeps_the_idle_agent_clock_active_without_a_video() {
    use crate::app::app_view::{TickDemand, tests::test_app_with_agent};

    let mut app = test_app_with_agent();
    assert_eq!(app.tick_demand(), TickDemand::None);
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    agent.task_progress.observe(&report(42));
    assert_chip(&mut app, "42%  ETA");
    assert_eq!(app.tick_demand(), TickDemand::Slow);
}

#[test]
fn only_the_running_prompts_error_stops_the_bar() {
    let mut app = running_job(42);
    for (pid, expected) in [("queued", "42%  ETA"), ("p1", "42%  Stopped")] {
        dispatch(
            Action::TaskComplete(TaskResult::PromptResponse {
                agent_id: AgentId(0),
                prompt_id: Some(pid.into()),
                result: Err("request failed".into()),
                http_status: None,
            }),
            &mut app,
        );
        assert_chip(&mut app, expected);
    }
}

#[test]
fn remote_terminal_stops_only_unfinished_work_on_failure() {
    for (percent, reason, expected) in [
        (42, "cancelled", "42%  Stopped"),
        (42, "error", "42%  Stopped"),
        (42, "end_turn", "42%  ETA"),
        (100, "cancelled", "100%  Done"),
    ] {
        for viewer in [false, true] {
            let mut app = running_job(percent);
            let agent = app.agents.get_mut(&AgentId(0)).unwrap();
            agent.attached_as_viewer = viewer;
            handle_ext_notification(
                &xai_turn_completed_notif("sess-1", "p1", reason, false),
                &mut app,
            );
            assert_chip(&mut app, expected);
        }
    }
}

#[test]
fn wake_failure_only_stops_the_active_wake() {
    let mut app = make_app_with_agent("sess-1");
    let wake = "task-completed-bg1";
    handle(
        make_viewer_chunk_with_turn_start("sess-1", wake, 5_000),
        &mut app,
    );
    app.agents
        .get_mut(&AgentId(0))
        .unwrap()
        .task_progress
        .observe(&report(42));

    for (id, expected) in [("task-completed-old", "42%  ETA"), (wake, "42%  Stopped")] {
        handle_ext_notification(
            &xai_turn_completed_notif("sess-1", id, "error", false),
            &mut app,
        );
        assert_chip(&mut app, expected);
    }
}

#[serial_test::serial(GROK_AGENT_DASHBOARD)]
#[test]
fn dashboard_stop_ends_the_countdown() {
    let mut app = running_job(42);
    dispatch(Action::OpenDashboard, &mut app);
    app.dashboard.as_mut().unwrap().selected = Some(
        crate::views::dashboard::DashboardRowId::TopLevel(AgentId(0)),
    );
    dispatch(Action::DashboardStop, &mut app);
    assert_chip(&mut app, "42%  Stopped");
}

#[test]
fn live_progress_bypasses_transcript_and_ignores_history() {
    let mut app = make_app_with_agent("sess-1");
    let id = AgentId(0);
    let result = report(42);
    send(&mut app, make_tool_call("report_progress"), true);
    send(&mut app, result.clone(), true);
    assert!(!app.agents.get_mut(&id).unwrap().task_progress.open());
    send(&mut app, make_tool_call("report_progress"), false);
    send(&mut app, result, false);
    let agent = app.agents.get_mut(&id).unwrap();
    assert_eq!(tool_call_block_count(agent), 0);
    assert!(agent.todo.todos().is_empty());
    let chip = render(agent, AppRenderParams::default());
    assert!(chip.contains("42%  ETA 1m30s"), "{chip}");
    let effects = dispatch(Action::ShowTaskProgress, &mut app);
    assert!(effects.is_empty());
    let agent = app.agents.get_mut(&id).unwrap();
    let window = render(agent, AppRenderParams::default());
    assert!(window.contains("Task progress"), "{window}");
    assert!(!agent.no_esc_consumer_pending());
    let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let _ = agent.handle_input(&esc, &ActionRegistry::defaults());
    let chip = render(agent, AppRenderParams::default());
    assert!(!chip.contains("Task progress") && chip.contains("42%  ETA"));
    let hidden = render(
        agent,
        AppRenderParams {
            hide_task_progress: true,
            ..Default::default()
        },
    );
    assert!(!hidden.contains("42%  ETA"));
    agent.bind_session_id(acp::SessionId::new("sess-2"));
    assert!(!agent.task_progress.open());
}
