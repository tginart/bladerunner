//! Purpose: Test the live progress route through the session handler.
//! Input: Synthetic ACP calls. Output: One local bar and no extra transcript rows.

use super::*;
use crate::actions::ActionRegistry;
use crate::app::actions::Action;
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

#[test]
fn live_progress_bypasses_transcript_and_ignores_history() {
    let mut app = make_app_with_agent("sess-1");
    let id = AgentId(0);
    let raw = serde_json::json!({
        "type":"TaskProgress", "title":"Release", "percent":42,
        "etaSeconds":90, "stopped":false
    });
    let result = acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
        acp::ToolCallId::new("tc-2"),
        acp::ToolCallUpdateFields::new()
            .status(acp::ToolCallStatus::Completed)
            .raw_output(raw),
    ));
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
