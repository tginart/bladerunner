//! Purpose: Verify SSH commands at the prompt boundary without a network.
//! Input: A pager fixture. Output: Connection requests or normal session actions.

use super::*;
use crate::ssh::{Operation, Outcome};
use uuid::Uuid;

#[test]
fn home_keeps_session_ids_visible_until_dismissed() {
    let mut app = test_app();
    let list = Outcome::Message("remote\nfirst-id\nsecond-id".into());
    assert!(super::super::ssh::finish(&mut app, Ok(list)).is_none());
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

#[test]
fn remote_detach_can_leave_a_turn_running_but_portal_cannot_copy_it() {
    let mut app = test_app_with_agent();
    app.ssh_client = Some(format!("{}@dev", Uuid::new_v4()).parse().unwrap());
    app.leader_mode = true;
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    agent.session.session_id = None;
    agent.session.state = AgentState::TurnRunning;
    assert!(dispatch(Action::SendPrompt("/ssh local".into()), &mut app).is_empty());
    let effects = dispatch(Action::SendPrompt("/ssh detach".into()), &mut app);
    assert!(effects.iter().any(|effect| matches!(effect, Effect::Quit)));
    assert!(app.active_agent().unwrap().session.state.is_turn_running());
    assert!(app.pending_ssh.is_none());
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

#[test]
fn returning_opens_the_import_in_the_original_folder() {
    let mut app = test_app_with_agent();
    let id = Uuid::new_v4();
    let action =
        super::super::ssh::finish(&mut app, Ok(Outcome::Load(id, "/home/me/project".into())));
    assert!(
        matches!(action, Some(Action::LoadSession(session, Some(dir), false))
        if session == id.to_string() && dir == std::path::Path::new("/home/me/project"))
    );
}
