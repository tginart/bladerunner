//! Purpose: Verify SSH commands at the prompt boundary without a network.
//! Input: A pager fixture. Output: Connection requests or normal session actions.

use super::*;
use crate::ssh::Operation;
use uuid::Uuid;

#[test]
fn home_keeps_session_ids_visible_until_dismissed() {
    let mut app = test_app();
    use crate::app::dispatch::ssh::{Event, receive};
    let _ = dispatch(Action::Ssh("list dev".into()), &mut app);
    let request = app.pending_ssh.take().unwrap();
    let (events, _rx) = tokio::sync::mpsc::unbounded_channel();
    let list = crate::ssh::backend::Response::Message("remote\nfirst-id\nsecond-id".into());
    assert!(receive(&mut app, Event::Ready(request, Ok(list)), &events).is_empty());
    assert!(matches!(app.welcome_doc_viewer,
        Some(crate::views::modal::ActiveModal::DocViewer { content, .. })
            if content.contains("first-id") && content.contains("second-id")));
}

#[test]
fn portal_binds_the_source_and_literal_remote_folder() {
    let mut app = test_app_with_agent();
    let source = Uuid::new_v4();
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    agent.session.session_id = Some(acp::SessionId::new(source.to_string()));
    agent.session.cwd = "/work/local".into();
    let command = r#"/ssh portal dev@box "project files/$data""#;
    assert!(dispatch(Action::SendPrompt(command.into()), &mut app).is_empty());
    let request = app.pending_ssh.unwrap();
    assert_eq!(request.host, "dev@box");
    assert_eq!(request.remote_dir.as_deref(), Some("project files/$data"));
    assert_eq!(request.local_dir, std::path::Path::new("/work/local"));
    assert_eq!(request.operation, Operation::Portal(source));
}

#[tokio::test]
async fn ssh_detach_keeps_the_ui_and_drops_only_the_remote_stream() {
    use crate::app::dispatch::ssh::{Event, receive};
    use crate::ssh::backend::{Attached, Response, Stream};
    use tokio::sync::mpsc::unbounded_channel;
    use tokio_util::sync::CancellationToken;

    let mut app = test_app_with_agent();
    let (events, _rx) = unbounded_channel();
    let (remote, _remote_rx) = unbounded_channel();
    let (_in_tx, rx) = unbounded_channel();
    let token = CancellationToken::new();
    let _ = dispatch(Action::Ssh("new dev".into()), &mut app);
    let request = app.pending_ssh.take().unwrap();
    app.ssh_busy = Some(app.active_view);
    let ready = Response::Attached(Box::new(Attached {
        id: acp::SessionId::new(Uuid::new_v4().to_string()),
        tx: remote,
        cwd: "/remote".into(),
        models: None,
        meta: None,
        commands: vec![],
        stream: Some(Stream {
            guard: token.clone().drop_guard(),
            rx,
            replay: vec![],
        }),
    }));
    let _ = receive(&mut app, Event::Ready(request, Ok(ready)), &events);
    let agent = app.agents.get_mut(&AgentId(1)).unwrap();
    agent.session.state = AgentState::TurnRunning;
    let _ = dispatch(Action::Ssh("local".into()), &mut app);
    assert!(app.pending_ssh.is_none());
    let effects = dispatch(Action::Ssh("detach".into()), &mut app);
    assert!(!effects.iter().any(|effect| matches!(effect, Effect::Quit)));
    assert!(token.is_cancelled());
    assert_eq!(app.active_view, ActiveView::Agent(AgentId(0)));
    assert_eq!(app.agents.len(), 1);
}

#[test]
fn local_and_remote_new_sessions_use_separate_paths() {
    let mut app = test_app_with_agent();
    let _ = dispatch(Action::Ssh("new local".into()), &mut app);
    assert!(app.pending_ssh.is_none());
    assert_eq!(app.agents.len(), 2);
    let _ = dispatch(Action::Ssh("new dev".into()), &mut app);
    assert_eq!(app.pending_ssh.as_ref().unwrap().operation, Operation::New);
    assert_eq!(app.agents.len(), 2);
}

#[test]
fn invalid_commands_never_connect() {
    for args in [
        "",
        "portal",
        "list",
        "resume host invalid",
        "new 'host",
        "-oProxyCommand=cmd",
        "detach",
    ] {
        let mut app = test_app_with_agent();
        assert!(dispatch(Action::Ssh(args.into()), &mut app).is_empty());
        assert!(app.pending_ssh.is_none(), "{args}");
    }
}

#[tokio::test]
async fn ssh_portal_changes_the_sender_without_replacing_the_view() {
    use crate::app::dispatch::ssh::{Event, receive, sender};
    use crate::ssh::backend::{Attached, Response, Stream};
    use tokio::sync::mpsc::unbounded_channel;
    use tokio_util::sync::CancellationToken;

    let mut app = test_app_with_agent();
    let source = Uuid::new_v4();
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    agent.session.session_id = Some(acp::SessionId::new(source.to_string()));
    agent.session.cwd = "/local".into();
    agent
        .scrollback
        .push_block(crate::scrollback::block::RenderBlock::system("history"));
    let before = agent.scrollback.len();
    let (events, _rx) = unbounded_channel();
    let (remote, _remote_rx) = unbounded_channel();
    let (_in_tx, rx) = unbounded_channel();
    let token = CancellationToken::new();
    let stream = Stream {
        guard: token.clone().drop_guard(),
        rx,
        replay: vec![],
    };
    for (command, stream, tx, cwd, host) in [
        ("portal dev", Some(stream), remote, "/remote", Some("dev")),
        ("local", None, app.acp_tx.clone(), "/local", None),
    ] {
        let _ = dispatch(Action::Ssh(command.into()), &mut app);
        let request = app.pending_ssh.take().unwrap();
        app.ssh_busy = Some(app.active_view);
        let id = acp::SessionId::new(Uuid::new_v4().to_string());
        let response = Response::Attached(Box::new(Attached {
            id: id.clone(),
            tx: tx.clone(),
            stream,
            cwd: cwd.into(),
            models: None,
            meta: None,
            commands: vec![],
        }));
        let effects = receive(&mut app, Event::Ready(request, Ok(response)), &events);
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::Quit | Effect::LoadSession { .. }))
        );
        assert_eq!(app.active_view, ActiveView::Agent(AgentId(0)));
        let agent = app.active_agent().unwrap();
        assert_eq!(agent.ssh_host.as_deref(), host);
        assert_eq!(agent.scrollback.len(), before);
        assert!(agent.session.acp_tx.same_channel(&tx));
        assert_eq!(agent.session.cwd, std::path::Path::new(cwd));
        let queue = Effect::QueueClear { session_id: id };
        assert!(sender(&app, &queue).same_channel(&tx));
        assert!(sender(&app, &Effect::FetchRoster).same_channel(&app.acp_tx));
    }
    assert!(token.is_cancelled());
}

#[test]
fn ssh_failed_setup_preserves_the_original_session() {
    use crate::app::dispatch::ssh::{Event, receive};
    let mut app = test_app_with_agent();
    let id = app.active_session_id().unwrap().to_owned();
    let _ = dispatch(Action::Ssh("new dev".into()), &mut app);
    let request = app.pending_ssh.take().unwrap();
    let (events, _rx) = tokio::sync::mpsc::unbounded_channel();
    app.ssh_busy = Some(app.active_view);
    let _ = receive(
        &mut app,
        Event::Ready(request, Err(anyhow::anyhow!("unreachable"))),
        &events,
    );
    assert!(app.ssh_busy.is_none());
    assert_eq!(app.active_session_id(), Some(id.as_str()));
    assert_eq!(app.agents.len(), 1);
    assert!(app.active_agent().unwrap().ssh_link.is_none());
}
