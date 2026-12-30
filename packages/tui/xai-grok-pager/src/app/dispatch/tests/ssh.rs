//! Purpose: Verify SSH commands at the prompt boundary without a network.
//! Input: A pager fixture. Output: Connection requests or normal session actions.

use super::*;
use crate::ssh::Operation;
use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use uuid::Uuid;

fn press_ssh(app: &mut AppView, key: KeyCode) {
    draw_ssh_panel(app);
    let event = InputEvent::Key(KeyEvent::new(key, KeyModifiers::NONE));
    if let crate::app::app_view::InputOutcome::Action(action) = app.handle_input(&event) {
        let _ = dispatch(action, app);
    }
}

#[test]
fn ssh_home_menu_starts_a_remote_chat_without_a_saved_session() {
    let mut app = test_app();
    let _ = dispatch(Action::Ssh(String::new()), &mut app);
    let menu = draw_ssh_panel(&mut app).join("\n");
    assert!(menu.contains("New remote chat"));
    assert!(!menu.contains("Continue this chat"));
    press_ssh(&mut app, KeyCode::Enter);
    let _ = app.handle_input(&InputEvent::Paste("someone@example.org".into()));
    press_ssh(&mut app, KeyCode::Enter);
    assert!(app.pending_ssh.is_none());
    press_ssh(&mut app, KeyCode::Enter);
    let request = app.pending_ssh.unwrap();
    assert_eq!(request.operation, Operation::New);
    assert_eq!(request.host, "someone@example.org");
    assert_eq!(request.remote_dir, None);
}

#[test]
fn ssh_menu_requires_an_explicit_copy_and_preserves_literal_paths() {
    let mut app = test_app_with_agent();
    let source = Uuid::new_v4();
    app.agents.get_mut(&AgentId(0)).unwrap().session.session_id = Some(source.to_string().into());
    let _ = dispatch(Action::SendPrompt("/ssh".into()), &mut app);
    let menu = draw_ssh_panel(&mut app).join("\n");
    assert!(menu.contains("Continue this chat"));
    press_ssh(&mut app, KeyCode::Enter);
    let _ = app.handle_input(&InputEvent::Paste("me@work".into()));
    press_ssh(&mut app, KeyCode::Enter);
    let path = "~/project's files/$code";
    let _ = app.handle_input(&InputEvent::Paste(path.into()));
    let folder = draw_ssh_panel(&mut app).join("\n");
    for text in ["me@work", "Copy & connect", "Files stay here", path] {
        assert!(folder.contains(text), "{folder}");
    }
    assert!(app.pending_ssh.is_none());
    press_ssh(&mut app, KeyCode::Enter);
    let request = app.pending_ssh.unwrap();
    assert_eq!(request.host, "me@work");
    assert_eq!(request.operation, Operation::Portal(source));
    assert_eq!(request.remote_dir.as_deref(), Some(path));
}

#[test]
fn ssh_menu_back_and_invalid_hosts_never_start_a_connection() {
    let mut app = test_app();
    let _ = dispatch(Action::Ssh("new".into()), &mut app);
    let _ = app.handle_input(&InputEvent::Paste("-oProxyCommand=bad".into()));
    press_ssh(&mut app, KeyCode::Enter);
    assert!(
        draw_ssh_panel(&mut app)
            .join("\n")
            .contains("valid SSH host")
    );
    press_ssh(&mut app, KeyCode::Esc);
    assert!(
        draw_ssh_panel(&mut app)
            .join("\n")
            .contains("New remote chat")
    );
    press_ssh(&mut app, KeyCode::Esc);
    assert!(app.ssh_setup.is_none() && app.pending_ssh.is_none());
}

#[test]
fn ssh_resume_picker_binds_the_selected_uuid_and_host() {
    use crate::app::dispatch::ssh::{Event, receive};
    use crate::ssh::{RemoteSession, backend::Response};
    let mut app = test_app();
    let _ = dispatch(Action::Ssh("resume dev".into()), &mut app);
    let request = app.pending_ssh.take().unwrap();
    assert_eq!(request.operation, Operation::List);
    app.ssh_busy = Some(app.active_view);
    let (events, _rx) = tokio::sync::mpsc::unbounded_channel();
    let rows = ["First", "Second"].map(|title| RemoteSession {
        id: Uuid::new_v4(),
        folder: "/remote/project files".into(),
        title: title.into(),
    });
    let id = rows[1].id;
    let ready = Event::Ready(request, Ok(Response::Sessions(rows.into())));
    let _ = receive(&mut app, ready, &events);
    press_ssh(&mut app, KeyCode::Down);
    let panel = draw_ssh_panel(&mut app).join("\n");
    assert!(
        panel.contains("Second") && panel.contains(&id.to_string()),
        "{panel}"
    );
    assert!(panel.contains("Ask"));
    press_ssh(&mut app, KeyCode::Enter);
    let request = app.pending_ssh.unwrap();
    assert_eq!(request.host, "dev");
    assert_eq!(request.operation, Operation::Resume(id));
}

#[tokio::test]
async fn ssh_remote_menu_can_detach_without_a_second_connection() {
    let mut app = test_app_with_agent();
    let _peer = resume_ssh(&mut app, Uuid::new_v4(), vec![]);
    let _ = dispatch(Action::Ssh(String::new()), &mut app);
    let menu = draw_ssh_panel(&mut app).join("\n");
    assert!(menu.contains("Return with chat") && menu.contains("dev"));
    assert!(!menu.contains("Sign in"));
    press_ssh(&mut app, KeyCode::Down);
    press_ssh(&mut app, KeyCode::Enter);
    assert!(app.active_agent().unwrap().ssh_link.is_none());
    assert!(app.pending_ssh.is_none());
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
        "portal dev dir extra",
        "list dev extra",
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
    use crate::views::hub_browser::HubBrowserState;
    use tokio::sync::mpsc::unbounded_channel;
    use tokio_util::sync::CancellationToken;
    use xai_grok_tools::implementations::grok_build::agent_hub::store::Hub;

    let mut app = test_app_with_agent();
    let source = Uuid::new_v4();
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    agent.session.session_id = Some(acp::SessionId::new(source.to_string()));
    agent.session.cwd = "/local".into();
    let root = tempfile::tempdir().unwrap();
    let hub = Hub::create(root.path(), "team").unwrap();
    agent.hub_browser = Some(HubBrowserState::open(hub, "me", None).unwrap());
    agent.plan_mode_active = true;
    agent.plan_mode_pending = Some(true);
    agent
        .scrollback
        .push_block(crate::scrollback::block::RenderBlock::system("history"));
    let before = agent.scrollback.len();
    let _ = dispatch(Action::OpenConfigAgentsModal(None), &mut app);
    assert!(app.active_agent().unwrap().agents_modal.is_some());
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
        assert!(!agent.has_hub_browser());
        assert!(agent.agents_modal.is_none());
        assert!(!agent.plan_mode_active);
        assert_eq!(agent.plan_mode_pending, None);
        assert_eq!(agent.scrollback.len(), before);
        assert!(agent.session.acp_tx.same_channel(&tx));
        assert_eq!(agent.session.cwd, std::path::Path::new(cwd));
        let queue = Effect::QueueClear { session_id: id };
        assert!(sender(&app, &queue).same_channel(&tx));
        assert!(sender(&app, &Effect::FetchRoster).same_channel(&app.acp_tx));
        let plan = dispatch(Action::EnterPlanMode { description: None }, &mut app);
        assert!(matches!(plan.as_slice(), [Effect::SetSessionMode { .. }]));
        assert!(sender(&app, &plan[0]).same_channel(&tx));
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
    app.ssh_setup = Some(crate::app::ssh_setup::SshSetup::new(
        app.active_view,
        crate::app::ssh_setup::Stage::Busy(request.clone(), crate::ssh::Progress::Checking),
    ));
    let _ = receive(
        &mut app,
        Event::Ready(request, Err(anyhow::anyhow!("unreachable"))),
        &events,
    );
    assert!(app.ssh_busy.is_none());
    assert_eq!(app.active_session_id(), Some(id.as_str()));
    assert_eq!(app.agents.len(), 1);
    assert!(app.active_agent().unwrap().ssh_link.is_none());
    let failure = draw_ssh_panel(&mut app).join("\n");
    assert!(failure.contains("unreachable") && failure.contains("Retry"));
    press_ssh(&mut app, KeyCode::Enter);
    let retry = app.pending_ssh.unwrap();
    assert_eq!(retry.host, "dev");
    assert_eq!(retry.approved, None);
}

fn show_setup(app: &mut AppView, command: &str, installed: Option<&str>) -> Vec<String> {
    use crate::app::dispatch::ssh::{Event, receive};
    use crate::ssh::{Setup, Source, backend::Response};

    let _ = dispatch(Action::Ssh(command.into()), app);
    let request = app.pending_ssh.take().unwrap();
    assert!(request.approved.is_none());
    app.ssh_busy = Some(app.active_view);
    let (events, _rx) = tokio::sync::mpsc::unbounded_channel();
    let setup = Setup {
        installed: installed.map(String::from),
        source: Source::Local,
    };
    let _ = receive(
        app,
        Event::Ready(request, Ok(Response::NeedsSetup(setup))),
        &events,
    );
    assert!(app.pending_ssh.is_none());
    draw_ssh_panel(app)
}

fn draw_ssh_panel(app: &mut AppView) -> Vec<String> {
    use ratatui::{buffer::Buffer, layout::Rect};

    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    app.ssh_setup.as_mut().unwrap().draw(&mut buf, area);
    buf.content
        .chunks(80)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

#[test]
fn ssh_release_download_animates_without_input() {
    use crate::app::ssh_setup::Stage;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let mut app = test_app();
    show_setup(&mut app, "new mini", None);
    let panel = app.ssh_setup.as_mut().unwrap();
    assert!(!panel.tick());
    let Stage::Confirm(_, setup) = &mut panel.stage else {
        panic!("expected setup consent");
    };
    setup.source = crate::ssh::Source::Release;
    let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let _ = app.handle_input(&enter);
    let first = draw_ssh_panel(&mut app);
    assert!(
        first
            .iter()
            .any(|row| row.contains("Downloading the release…"))
    );
    assert_eq!(app.tick_demand(), crate::app::app_view::TickDemand::Fast);
    for _ in 0..crate::views::turn_status::SPINNER_DIVISOR {
        app.tick();
    }
    assert_ne!(draw_ssh_panel(&mut app), first);
}

#[tokio::test]
async fn ssh_portal_progress_can_hide_without_dropping_the_copy_or_the_source() {
    use crate::app::dispatch::ssh::{Event, receive, start};
    use crate::ssh::Progress;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = test_app_with_agent();
    let source = Uuid::new_v4().to_string();
    app.agents.get_mut(&AgentId(0)).unwrap().session.session_id = Some(source.clone().into());
    let _ = dispatch(Action::Ssh("portal mini".into()), &mut app);
    let request = app.pending_ssh.clone().unwrap();
    let (events, _rx) = tokio::sync::mpsc::unbounded_channel();
    // Inject events before the task can run on this single-threaded runtime.
    assert!(start(&mut app, &events));
    let progress = Event::Progress(Progress::Copying {
        copied: 36 * 1024 * 1024,
        total: 72 * 1024 * 1024,
    });
    let _ = receive(&mut app, progress, &events);
    let rows = draw_ssh_panel(&mut app);
    assert!(rows.iter().any(|row| row.contains("Session to mini")));
    assert!(
        rows.iter()
            .any(|row| row.contains("50%") && row.contains("36.0 / 72.0 MiB"))
    );
    assert!(rows.iter().any(|row| row.contains("Hide Esc")));
    let esc = crossterm::event::Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let _ = app.handle_input(&esc);
    assert!(app.ssh_setup.is_none() && app.ssh_busy.is_some());
    let _ = receive(
        &mut app,
        Event::Progress(Progress::Opening(Uuid::new_v4())),
        &events,
    );
    assert!(app.ssh_setup.is_none());
    let _ = receive(
        &mut app,
        Event::Ready(request, Err(anyhow::anyhow!("interrupted"))),
        &events,
    );
    assert!(app.ssh_busy.is_none());
    assert_eq!(app.active_session_id(), Some(source.as_str()));
}

/// Purpose: Show the same credential prompt as a portal with a missing key.
/// Input: A synthetic host response. Output: An unapproved portal in the original tab.
fn show_credential_prompt(action: crate::ssh::credentials::Remedy) -> AppView {
    use crate::app::dispatch::ssh::{Event, receive};
    use crate::ssh::{backend::Response, credentials::Prompt};

    let mut app = test_app_with_agent();
    app.agents.get_mut(&AgentId(0)).unwrap().session.session_id =
        Some(Uuid::new_v4().to_string().into());
    let _ = dispatch(Action::Ssh("portal studio".into()), &mut app);
    let request = app.pending_ssh.take().unwrap();
    app.ssh_busy = Some(app.active_view);
    let (events, _rx) = tokio::sync::mpsc::unbounded_channel();
    let response = Response::NeedsCredential(Prompt {
        model: "openai/gpt-5".into(),
        action,
    });
    let _ = receive(&mut app, Event::Ready(request, Ok(response)), &events);
    app
}

#[test]
fn ssh_key_copy_requires_a_visible_explicit_action_and_expires_after_failure() {
    use crate::app::dispatch::ssh::{Event, receive};
    use crate::ssh::credentials::{Consent, Remedy};

    let consent = Consent::for_key("studio", "openai/gpt-5", "platform/openai", "fixture-key");
    let mut app = show_credential_prompt(Remedy::Copy(consent.clone()));
    let copy = InputEvent::Key(KeyEvent::new(KeyCode::Char('C'), KeyModifiers::SHIFT));
    let _ = app.handle_input(&copy);
    assert!(app.pending_ssh.is_none());
    let panel = draw_ssh_panel(&mut app).join("\n");
    for label in ["studio", "openai/gpt-5", "Copy key via SCP", "Recheck"] {
        assert!(panel.contains(label), "{panel}");
    }
    assert!(!panel.contains("fixture-key"));
    press_ssh(&mut app, KeyCode::Char('c'));
    assert!(app.pending_ssh.is_none());
    let _ = app.handle_input(&copy);
    let request = app.pending_ssh.take().unwrap();
    assert_eq!(request.model_consent, Some(consent));
    app.ssh_busy = Some(app.active_view);
    let (events, _rx) = tokio::sync::mpsc::unbounded_channel();
    let failed = Event::Ready(request, Err(anyhow::anyhow!("SCP failed")));
    let _ = receive(&mut app, failed, &events);
    press_ssh(&mut app, KeyCode::Enter);
    assert!(app.pending_ssh.unwrap().model_consent.is_none());
}

#[test]
fn ssh_recheck_cancel_and_unverified_hosts_do_not_authorize_copy() {
    use crate::ssh::credentials::{Consent, Remedy};

    let copy = || {
        Remedy::Copy(Consent::for_key(
            "studio",
            "openai/gpt-5",
            "platform/openai",
            "fixture-key",
        ))
    };
    let mut app = show_credential_prompt(copy());
    press_ssh(&mut app, KeyCode::Enter);
    assert!(app.pending_ssh.unwrap().model_consent.is_none());
    let mut app = show_credential_prompt(copy());
    press_ssh(&mut app, KeyCode::Esc);
    assert!(app.pending_ssh.is_none() && app.ssh_setup.is_none());
    let mut app = show_credential_prompt(Remedy::SignIn);
    assert!(!draw_ssh_panel(&mut app).join("\n").contains("Copy key"));
    press_ssh(&mut app, KeyCode::Char('C'));
    assert!(app.pending_ssh.is_none());
    let mut app = show_credential_prompt(Remedy::Unverified);
    press_ssh(&mut app, KeyCode::Enter);
    let consent = app.pending_ssh.unwrap().model_consent.unwrap();
    assert_eq!(consent, Consent::unchecked("studio", "openai/gpt-5".into()));
    assert_ne!(
        consent,
        Consent::for_key("studio", "openai/gpt-5", "platform/openai", "fixture-key")
    );
}

#[test]
fn ssh_codex_device_login_keeps_the_portal_for_recheck() {
    use crate::ssh::{Connection, credentials::Remedy};
    let login = Connection::new("studio").unwrap();
    let mut app = show_credential_prompt(Remedy::CodexLogin(login));
    let panel = draw_ssh_panel(&mut app).join("\n");
    assert!(panel.contains("Sign in to Codex") && !panel.contains("Copy key"));
    press_ssh(&mut app, KeyCode::Enter);
    assert!(app.pending_ssh_login.take().is_some());
    assert!(app.pending_ssh.is_none());
    press_ssh(&mut app, KeyCode::Enter);
    let request = app.pending_ssh.unwrap();
    assert_eq!(request.host, "studio");
    assert!(request.model_consent.is_none());
}

#[test]
fn ssh_open_copy_resumes_after_import_without_a_second_transfer() {
    use crate::app::dispatch::ssh::{Event, receive};
    use crate::app::ssh_setup::{SshSetup, Stage};
    use crate::ssh::Progress;
    let mut app = test_app_with_agent();
    let source = Uuid::new_v4();
    let saved = Uuid::new_v4();
    app.agents.get_mut(&AgentId(0)).unwrap().session.session_id = Some(source.to_string().into());
    let _ = dispatch(Action::Ssh("portal dev".into()), &mut app);
    let request = app.pending_ssh.take().unwrap();
    app.ssh_busy = Some(app.active_view);
    app.ssh_setup = Some(SshSetup::new(
        app.active_view,
        Stage::Busy(request.clone(), Progress::Preparing),
    ));
    let (events, _rx) = tokio::sync::mpsc::unbounded_channel();
    let _ = receive(&mut app, Event::Progress(Progress::Opening(saved)), &events);
    let failed = Event::Ready(request, Err(anyhow::anyhow!("Could not open chat")));
    let _ = receive(&mut app, failed, &events);
    let message = draw_ssh_panel(&mut app).join("\n");
    assert!(message.contains("Chat saved on dev") && message.contains("Open copy"));
    press_ssh(&mut app, KeyCode::Enter);
    assert_eq!(app.pending_ssh.unwrap().operation, Operation::Resume(saved));
}

#[test]
fn ssh_click_retries_the_same_portal_once() {
    use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
    let mut app = test_app_with_agent();
    let source = Uuid::new_v4();
    app.agents.get_mut(&AgentId(0)).unwrap().session.session_id =
        Some(acp::SessionId::new(source.to_string()));
    let rows = show_setup(
        &mut app,
        "portal mini 'project files'",
        Some("1.2.0 (08de7f8)"),
    );
    assert!(rows.iter().any(|line| line.contains("SSH backend on mini")));
    let (row, column) = rows
        .iter()
        .enumerate()
        .find_map(|(y, line)| line.find("Update & retry").map(|x| (y as u16, x as u16)))
        .unwrap();
    let click = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: crossterm::event::KeyModifiers::NONE,
    });
    let _ = app.handle_input(&click);
    let retry = app.pending_ssh.take().unwrap();
    assert_eq!(retry.approved, Some(crate::ssh::Source::Local));
    assert_eq!(retry.host, "mini");
    assert_eq!(retry.operation, Operation::Portal(source));
    assert_eq!(retry.remote_dir.as_deref(), Some("project files"));
    let _ = app.handle_input(&click);
    assert!(app.pending_ssh.is_none());
}

#[test]
fn ssh_home_offers_install_and_escape_cancels() {
    use crossterm::event::{Event, KeyCode, KeyEvent};
    let mut app = test_app();
    let rows = show_setup(&mut app, "check mini", None);
    assert!(rows.iter().any(|row| row.contains("Install")));
    let key = |code| Event::Key(KeyEvent::new(code, crossterm::event::KeyModifiers::NONE));
    let _ = app.handle_input(&key(KeyCode::Esc));
    assert!(app.ssh_setup.is_none() && app.pending_ssh.is_none());
    show_setup(&mut app, "new mini", None);
    let _ = app.handle_input(&key(KeyCode::Enter));
    let retry = app.pending_ssh.unwrap();
    assert_eq!(retry.operation, Operation::New);
    assert_eq!(retry.approved, Some(crate::ssh::Source::Local));
}

struct SshPeer {
    requests: xai_acp_lib::AcpAgentRx,
    notifications: xai_acp_lib::AcpClientTx,
    events: tokio::sync::mpsc::UnboundedReceiver<crate::app::dispatch::ssh::Event>,
}

/// Purpose: Exercise the setup buffer and the real tab installation without an SSH process.
/// Input: A saved session and messages that arrive before its load completes.
/// Output: The remote tab and the channels for its peer.
fn resume_ssh(app: &mut AppView, id: Uuid, replay: Vec<xai_acp_lib::AcpClientMessage>) -> SshPeer {
    use crate::app::dispatch::ssh::{Event, receive};
    use crate::ssh::backend::{Attached, Response, Stream};
    use tokio::sync::mpsc::unbounded_channel;
    use tokio_util::sync::CancellationToken;

    let (events, event_rx) = unbounded_channel();
    let (tx, requests) = unbounded_channel();
    let (notifications, rx) = unbounded_channel();
    let mut stream = Stream {
        guard: CancellationToken::new().drop_guard(),
        rx,
        replay: Vec::new(),
    };
    let _ = dispatch(Action::Ssh(format!("resume dev {id}")), app);
    let request = app.pending_ssh.take().unwrap();
    app.ssh_busy = Some(app.active_view);
    for message in replay {
        stream.buffer_replay(message).unwrap();
    }
    let ready = Response::Attached(Box::new(Attached {
        id: acp::SessionId::new(id.to_string()),
        tx,
        cwd: app.cwd.clone(),
        models: None,
        meta: None,
        commands: vec![],
        stream: Some(stream),
    }));
    let _ = receive(app, Event::Ready(request, Ok(ready)), &events);
    assert!(app.active_agent().unwrap().ssh_link.is_some());
    SshPeer {
        requests,
        notifications,
        events: event_rx,
    }
}

#[tokio::test]
async fn ssh_never_searches_or_previews_local_files() {
    let mut app = test_app_with_agent();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("local.txt"), "local only").unwrap();
    app.cwd = dir.path().to_owned();
    let _peer = resume_ssh(&mut app, Uuid::new_v4(), vec![]);
    let agent_id = app.active_agent().unwrap().session.id;
    let agent = app.agents.get_mut(&agent_id).unwrap();
    agent.prompt.append_text("@local");
    assert_eq!(agent.prompt.text(), "@local");
    assert!(agent.prompt.file_search.context().is_none());
    assert!(!agent.prompt.file_search.daemon_is_built());
    agent.open_line_viewer(std::path::Path::new("local.txt"), None);
    assert!(agent.line_viewer.is_none());
}

#[test]
fn ssh_switch_at_the_same_path_discards_old_matches_and_restores_local_search() {
    use crate::views::prompt_widget::KIND_FILE_REF;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = test_app_with_agent();
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    agent.set_session_cwd(dir.path());
    agent.prompt.append_text("@local");
    assert!(agent.prompt.file_search.daemon_is_built());
    agent.set_session_location(dir.path(), Some("mini".into()));
    assert!(agent.prompt.file_search.context().is_none());
    assert!(!agent.prompt.file_search.daemon_is_built());
    agent.prompt.set_text("");
    agent
        .prompt
        .textarea
        .insert_element("@local.txt", KIND_FILE_REF, None);
    assert!(!agent.prompt.file_ref_near_cursor());
    for key in [
        KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE),
    ] {
        let _ = agent.prompt.handle_key(&key);
        assert!(agent.prompt.pending_viewer_request.is_none());
    }
    agent.set_session_location(dir.path(), None);
    agent.prompt.set_text("");
    agent.prompt.append_text("@local");
    assert!(agent.prompt.file_search.context().is_some());
    assert!(agent.prompt.file_search.daemon_is_built());
}

#[tokio::test]
async fn ssh_return_waits_for_a_review_question_even_after_the_modal_closes() {
    let mut app = test_app_with_agent();
    let id = Uuid::new_v4();
    let _peer = resume_ssh(&mut app, id, vec![]);
    let agent_id = app.active_agent().unwrap().session.id;
    dispatch_task_result(
        TaskResult::ChangesLoaded {
            agent_id,
            session_id: id.to_string().into(),
            files: vec![],
            hunks: vec![],
            post_action: false,
        },
        &mut app,
    );
    let agent = app.agents.get_mut(&agent_id).unwrap();
    agent.active_modal = None;
    let chat = agent.review_chat.clone().unwrap();
    {
        let mut chat = chat.borrow_mut();
        chat.prompt.append_text("@file");
        chat.current_child_id = Some("review-child".into());
        chat.busy = true;
    }
    assert!(dispatch(Action::Ssh("local".into()), &mut app).is_empty());
    assert!(app.pending_ssh.is_none());
    assert!(app.active_agent().unwrap().ssh_link.is_some());
    assert!(chat.borrow().busy);
    assert!(!chat.borrow().prompt.file_search.daemon_is_built());
    chat.borrow_mut().busy = false;
    let _ = dispatch(Action::Ssh("local".into()), &mut app);
    assert_eq!(app.pending_ssh.unwrap().operation, Operation::Return(id));
}

#[tokio::test]
async fn ssh_prevents_local_agent_model_edits() {
    use crate::views::agents_modal::AgentsTab;
    let mut app = test_app_with_agent();
    resume_ssh(&mut app, Uuid::new_v4(), vec![]);
    for tab in [None, Some(AgentsTab::Agents), Some(AgentsTab::Personas)] {
        assert!(dispatch(Action::OpenConfigAgentsModal(tab), &mut app).is_empty());
        let agent = app.active_agent().unwrap();
        assert!(agent.agents_modal.is_none());
        assert!(agent.toast.as_ref().unwrap().0.contains("/ssh local"));
    }
}

#[tokio::test]
async fn ssh_rejects_local_hub_browser_before_lookup() {
    let mut app = test_app_with_agent();
    resume_ssh(&mut app, Uuid::new_v4(), vec![]);
    let open = Action::OpenHubBrowser {
        hub: Some("team".into()),
        channel: None,
    };
    assert!(dispatch(open, &mut app).is_empty());
    let agent = app.active_agent().unwrap();
    assert!(!agent.has_hub_browser());
    assert!(agent.toast.as_ref().unwrap().0.contains("/ssh local"));
}

#[tokio::test]
async fn ssh_blocks_remember_before_rewrite_and_local_save() {
    use crate::app::agent_view::PromptInputMode;
    let mut app = test_app_with_agent();
    let local = AgentId(0);
    app.agents.get_mut(&local).unwrap().session.session_id =
        Some(acp::SessionId::new(Uuid::new_v4().to_string()));
    let rewrite = dispatch(Action::SendRememberNote("local note".into()), &mut app);
    assert!(matches!(
        rewrite.as_slice(),
        [Effect::RewriteMemoryNote { .. }]
    ));
    let _ = dispatch(Action::Ssh("portal dev".into()), &mut app);
    assert!(
        app.pending_ssh.is_none(),
        "preserve the local note until review"
    );
    let review = app
        .agents
        .get_mut(&local)
        .unwrap()
        .active_modal
        .take()
        .unwrap();

    resume_ssh(&mut app, Uuid::new_v4(), vec![]);
    assert!(dispatch(Action::EnterRememberMode, &mut app).is_empty());
    let agent = app.active_agent().unwrap();
    assert_eq!(agent.prompt_input_mode, PromptInputMode::Normal);
    assert!(agent.toast.as_ref().unwrap().0.contains("/ssh local"));
    let remote = agent.session.id;
    assert!(dispatch(Action::SendRememberNote("private".into()), &mut app).is_empty());
    assert!(app.active_agent().unwrap().active_modal.is_none());

    // Even a stale review cannot issue a local disk write from this tab.
    app.agents.get_mut(&remote).unwrap().active_modal = Some(review);
    assert!(dispatch(Action::SaveRememberNoteFromModal, &mut app).is_empty());
    let review = app.agents.get_mut(&remote).unwrap().active_modal.take();
    app.agents.get_mut(&local).unwrap().active_modal = review;
    app.active_view = ActiveView::Agent(local);
    assert!(matches!(
        dispatch(Action::SaveRememberNoteFromModal, &mut app).as_slice(),
        [Effect::SaveMemoryNote { text, .. }] if text == "local note"
    ));
}

#[tokio::test]
async fn ssh_duplicate_resume_cannot_reset_an_open_sessions_permissions() {
    let mut app = test_app_with_agent();
    let id = Uuid::new_v4();
    resume_ssh(&mut app, id, vec![]);
    app.active_view = ActiveView::Agent(AgentId(0));
    let _ = dispatch(Action::Ssh(format!("resume dev {id}")), &mut app);
    assert!(app.pending_ssh.is_none());
}

#[tokio::test]
async fn ssh_pull_request_viewer_never_fetches_from_a_matching_local_path() {
    use crate::views::pull_request::summary::Control;
    let mut app = test_app_with_agent();
    resume_ssh(&mut app, Uuid::new_v4(), vec![]);
    assert!(app.active_agent().unwrap().session.cwd.is_dir());
    for action in [
        Action::OpenPullRequest(String::new()),
        Action::OpenPullRequest("123".into()),
        Action::PullRequestControl(Control::Open),
        Action::PullRequestControl(Control::Refresh),
    ] {
        assert!(dispatch(action, &mut app).is_empty());
        assert!(app.active_agent().unwrap().pull_request.is_none());
    }
    app.active_view = ActiveView::Agent(AgentId(0));
    assert!(matches!(
        dispatch(Action::OpenPullRequest("123".into()), &mut app).as_slice(),
        [Effect::FetchPullRequest { target, .. }] if target == "123"
    ));
}

#[tokio::test]
async fn ssh_auto_shutdown_reaches_each_affected_client_once() {
    use xai_acp_lib::{AcpAgentMessage, AcpArgs, AcpClientMessage};
    let mut app = test_app_with_agent();
    let (tx, mut local) = tokio::sync::mpsc::unbounded_channel();
    app.acp_tx = tx;
    let mut first = resume_ssh(&mut app, Uuid::new_v4(), vec![]);
    app.active_view = ActiveView::Agent(AgentId(0));
    let mut second = resume_ssh(&mut app, Uuid::new_v4(), vec![]);
    app.auto_mode_gate = true;
    app.current_ui.permission_mode = Some("auto".into());
    for agent in app.agents.values_mut() {
        agent.session.auto_mode = true;
    }
    let update = AcpClientMessage::ExtNotification(AcpArgs {
        request: acp::ExtNotification::new(
            "x.ai/settings/update",
            serde_json::value::to_raw_value(
                &serde_json::json!({"auto_permission_mode_enabled": false}),
            )
            .unwrap()
            .into(),
        ),
        response_tx: tokio::sync::oneshot::channel().0,
    });
    crate::app::acp_handler::handle(update, &mut app);
    assert_eq!(app.current_ui.permission_mode.as_deref(), Some("ask"));
    assert!(app.agents.values().all(|a| !a.session.is_auto()));
    for rx in [&mut local, &mut first.requests, &mut second.requests] {
        let AcpAgentMessage::ExtNotification(args) = rx.try_recv().unwrap() else {
            panic!("expected a permission update");
        };
        assert_eq!(args.request.method.as_ref(), "x.ai/yolo_mode_changed");
        let params: serde_json::Value = serde_json::from_str(args.request.params.get()).unwrap();
        assert_eq!(
            params,
            serde_json::json!({"auto_mode": false, "permission_mode": "ask"})
        );
        assert!(rx.is_empty());
    }
}

#[tokio::test]
async fn ssh_current_delete_follows_cancellation_but_picker_delete_stays_local() {
    use crate::app::dispatch::ssh::sender;
    let mut app = test_app_with_agent();
    let id = Uuid::new_v4();
    resume_ssh(&mut app, id, vec![]);
    let remote = app.active_agent().unwrap().session.acp_tx.clone();
    let effects = dispatch(
        Action::DeleteCurrentSessionAnswered { confirmed: true },
        &mut app,
    );
    assert!(matches!(
        effects.as_slice(),
        [Effect::CancelTurn { .. }, Effect::DeleteSession { .. }]
    ));
    app.active_view = ActiveView::Agent(AgentId(0));
    for effect in effects {
        assert!(sender(&app, &effect).same_channel(&remote));
    }
    let local = Effect::DeleteSession {
        source: "local".into(),
        session_id: id.to_string(),
        cwd: app.cwd.display().to_string(),
        after: crate::app::actions::AfterSessionDelete::Stay,
    };
    assert!(sender(&app, &local).same_channel(&app.acp_tx));
}

#[tokio::test]
async fn ssh_review_stream_only_accepts_the_owning_connection() {
    use crate::app::dispatch::ssh::receive;
    use crate::views::review_chat::ReviewChatState;
    use std::{cell::RefCell, rc::Rc};
    use xai_acp_lib::{AcpArgs, AcpClientMessage};
    use xai_grok_shell::extensions::review_chat::ReviewAnchor;
    let mut app = test_app_with_agent();
    let mut other = resume_ssh(&mut app, Uuid::new_v4(), vec![]);
    app.active_view = ActiveView::Agent(AgentId(0));
    let id = Uuid::new_v4();
    let mut owner = resume_ssh(&mut app, id, vec![]);
    let mut chat = ReviewChatState::new(id.to_string(), &app.cwd);
    chat.prompt.set_text("Explain this change");
    let request = chat
        .begin_question(ReviewAnchor {
            path: "sample.py".into(),
            hunk_id: "h1".into(),
            patch: "+new".into(),
            comparison: "baseline".into(),
        })
        .unwrap();
    let shared = Rc::new(RefCell::new(chat));
    let agent_id = app.active_agent().unwrap().session.id;
    app.agents.get_mut(&agent_id).unwrap().review_chat = Some(shared.clone());
    let (events, _rx) = tokio::sync::mpsc::unbounded_channel();
    for (peer, text) in [(&mut other, "wrong tab"), (&mut owner, "partial answer")] {
        let update = acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(
            acp::ContentBlock::Text(acp::TextContent::new(text)),
        ));
        peer.notifications
            .send(AcpClientMessage::SessionNotification(AcpArgs {
                request: acp::SessionNotification::new(request.child_id.clone(), update),
                response_tx: tokio::sync::oneshot::channel().0,
            }))
            .unwrap();
        let event = peer.events.recv().await.unwrap();
        let _ = receive(&mut app, event, &events);
    }
    assert!(shared.borrow().busy);
    assert_eq!(shared.borrow().exchanges[0].answer, "partial answer");
}

#[tokio::test]
async fn ssh_resume_keeps_permission_and_question_replies_live() {
    use tokio::sync::oneshot::{channel, error::TryRecvError};
    use xai_acp_lib::{AcpArgs, AcpClientMessage};
    let mut app = test_app_with_agent();
    let id = Uuid::new_v4();
    let (response_tx, mut permission_rx) = channel();
    let permission = AcpClientMessage::RequestPermission(AcpArgs {
        request: acp::RequestPermissionRequest::new(
            acp::SessionId::new(id.to_string()),
            acp::ToolCallUpdate::new(acp::ToolCallId::new("call-1"), Default::default()),
            vec![],
        ),
        response_tx,
    });
    let (response_tx, mut question_rx) = channel();
    let params = serde_json::json!({
        "sessionId": id.to_string(),
        "toolCallId": "call-2",
        "questions": [],
        "mode": "default"
    });
    let question = AcpClientMessage::ExtMethod(AcpArgs {
        request: acp::ExtRequest::new(
            "x.ai/ask_user_question",
            serde_json::value::to_raw_value(&params).unwrap().into(),
        ),
        response_tx,
    });
    resume_ssh(&mut app, id, vec![permission, question]);
    let agent = app.active_agent().unwrap();
    assert_eq!(agent.permission_queue.len(), 1);
    assert!(agent.question_view.is_some());
    assert!(matches!(permission_rx.try_recv(), Err(TryRecvError::Empty)));
    assert!(matches!(question_rx.try_recv(), Err(TryRecvError::Empty)));
}

#[tokio::test]
async fn ssh_rejects_local_files_and_forks_even_if_the_remote_path_exists() {
    let mut app = test_app_with_agent();
    resume_ssh(&mut app, Uuid::new_v4(), vec![]);
    let original = app.active_view;
    assert!(app.active_agent().unwrap().session.cwd.is_dir());
    assert!(dispatch(Action::OpenFileBrowser, &mut app).is_empty());
    assert!(app.active_agent().unwrap().file_browser.is_none());
    assert!(dispatch(Action::ToggleDesktop, &mut app).is_empty());
    assert!(app.active_agent().unwrap().desktop.is_none());
    for worktree in [Some(false), Some(true), None] {
        assert!(dispatch(Action::Fork(fork_args(worktree, None)), &mut app).is_empty());
        assert!(app.active_agent().unwrap().question_view.is_none());
        assert_eq!(app.active_view, original);
        assert_eq!(app.agents.len(), 2);
    }
}

#[tokio::test]
async fn ssh_catalog_updates_do_not_cross_backend_boundaries() {
    use xai_acp_lib::{AcpArgs, AcpClientMessage};
    let update = |name: &str| {
        let id = acp::ModelId::new(name.to_owned());
        let state = acp::SessionModelState::new(id.clone(), vec![acp::ModelInfo::new(id, name)]);
        AcpClientMessage::ExtNotification(AcpArgs {
            request: acp::ExtNotification::new(
                "x.ai/models/update",
                serde_json::value::to_raw_value(&state).unwrap().into(),
            ),
            response_tx: tokio::sync::oneshot::channel().0,
        })
    };
    let mut app = test_app_with_agent();
    crate::app::acp_handler::handle(update("local-before"), &mut app);
    resume_ssh(&mut app, Uuid::new_v4(), vec![update("remote")]);
    let has_only = |models: &ModelState, name: &str| {
        assert_eq!(models.available.len(), 1);
        assert!(
            models
                .available
                .contains_key(&acp::ModelId::new(name.to_owned()))
        );
    };
    has_only(&app.models, "local-before");
    has_only(&app.agents[&AgentId(0)].session.models, "local-before");
    crate::app::acp_handler::handle(update("local-after"), &mut app);
    has_only(&app.active_agent().unwrap().session.models, "remote");
    has_only(&app.agents[&AgentId(0)].session.models, "local-after");
    has_only(&app.models, "local-after");
    app.active_view = ActiveView::Agent(AgentId(0));
    resume_ssh(&mut app, Uuid::new_v4(), vec![update("another-remote")]);
    has_only(
        &app.active_agent().unwrap().session.models,
        "another-remote",
    );
    has_only(&app.agents[&AgentId(1)].session.models, "remote");
    has_only(&app.models, "local-after");
}
