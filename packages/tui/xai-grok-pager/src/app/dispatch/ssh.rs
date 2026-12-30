//! Purpose: Route SSH commands to the local terminal or the remote leader.
//! Input: A command and the active tab. Output: A deferred connection or a session action.

use crate::app::agent::AgentId;
use crate::ssh::backend::{self, Attached, Response};
use crate::ssh::credentials::{Consent, Remedy};
use anyhow::{Context, Result, bail, ensure};
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;
use xai_acp_lib::{AcpAgentTx, AcpClientMessage};

use crate::app::actions::{Action, Effect};
use crate::app::app_view::{ActiveView, AppView, InputOutcome};
use crate::app::ssh_setup::{Choice, Picker, SshSetup, Stage};
use crate::scrollback::block::RenderBlock;
use crate::slash::commands::ssh::USAGE;
use crate::ssh::{Operation, Progress, Request, Source};

pub(super) fn dispatch_ssh(app: &mut AppView, args: &str) -> Vec<Effect> {
    match route(app, args) {
        Ok(Some(action)) => super::dispatch(action, app),
        Ok(None) => vec![],
        Err(e) => {
            report(app, &format!("{e:#}"));
            vec![]
        }
    }
}

/// Purpose: Bind both folders and the source session before the transfer starts.
/// Input: The current terminal and shell-quoted arguments.
/// Output: A local action or one request for the event loop.
fn route(app: &mut AppView, args: &str) -> Result<Option<Action>> {
    let words = shlex::split(args).context("Unclosed quote in /ssh")?;
    let args: Vec<_> = words.iter().map(String::as_str).collect();
    if matches!(args.as_slice(), ["help"]) {
        report(app, USAGE);
        return Ok(None);
    }
    ensure!(
        app.pending_ssh.is_none()
            && app.ssh_busy.is_none()
            && app.ssh_setup.is_none()
            && app.pending_ssh_login.is_none(),
        "SSH connection already pending"
    );
    if args.is_empty() {
        let remote = app
            .active_agent()
            .and_then(|agent| agent.ssh_host.as_deref());
        let menu = Picker::menu(remote, app.active_session_id().is_some());
        show_picker(app, menu);
        return Ok(None);
    }
    if let Some(agent) = app.active_agent()
        && let Some(link) = agent.ssh_link.as_ref()
    {
        let host = agent.ssh_host.clone().context("Missing SSH host")?;
        let local_dir = link.local_dir.clone();
        match args.as_slice() {
            ["detach"] => return Ok(detach(app, agent.session.id)),
            ["new", "local"] => {
                let (_, effects) =
                    super::session::lifecycle::create_session_at(app, None, local_dir, false);
                app.pending_effects.extend(effects);
                return Ok(None);
            }
            ["local"] | ["back"] | ["portal", "local"] => {
                app.pending_ssh = Some(Request {
                    approved: None,
                    model_consent: None,
                    host,
                    local_dir,
                    operation: Operation::Return(source_session(app)?),
                    remote_dir: None,
                });
            }
            ["new"] => {
                app.pending_ssh = Some(Request {
                    approved: None,
                    model_consent: None,
                    host,
                    local_dir,
                    operation: Operation::New,
                    remote_dir: Some(agent.session.cwd.to_string_lossy().into_owned()),
                });
            }
            _ => bail!("Use /new, /ssh local, /ssh new local or /ssh detach"),
        }
        return Ok(None);
    }
    let (operation, host, dir) = match args.as_slice() {
        ["new", "local"] | ["local"] => return Ok(Some(Action::NewSession)),
        [verb @ ("new" | "portal" | "check" | "install" | "login" | "list" | "resume")] => {
            if *verb == "portal" {
                source_session(app)?;
            }
            show_picker(app, Picker::hosts(verb));
            return Ok(None);
        }
        ["check", host] => (Operation::Check, host, None),
        ["install", host] => (Operation::Install, host, None),
        ["login", host] => (Operation::Login, host, None),
        ["list" | "resume", host] => (Operation::List, host, None),
        ["resume", host, id] => (
            Operation::Resume(id.parse().context("Use the session UUID from /ssh list")?),
            host,
            None,
        ),
        ["portal", host, dir @ ..] if dir.len() <= 1 => {
            (Operation::Portal(source_session(app)?), host, dir.first())
        }
        ["new", host, dir @ ..] if dir.len() <= 1 => (Operation::New, host, dir.first()),
        [
            "new" | "portal" | "resume" | "check" | "login" | "install" | "list" | "detach"
            | "back" | "local",
            ..,
        ] => bail!(USAGE),
        [host, dir @ ..] if dir.len() <= 1 => (Operation::New, host, dir.first()),
        _ => bail!(USAGE),
    };
    ensure!(
        *host != "local",
        "Use /ssh new local to start a local session."
    );
    crate::ssh::validate_host(host)?;
    check_resume(app, operation)?;
    let local_dir = app
        .active_agent()
        .map_or_else(|| app.cwd.clone(), |a| a.session.cwd.clone());
    app.pending_ssh = Some(Request {
        approved: None,
        model_consent: None,
        operation,
        host: (*host).into(),
        remote_dir: dir.map(|dir| (*dir).into()),
        local_dir,
    });
    Ok(None)
}

fn show_picker(app: &mut AppView, picker: Picker) {
    let source = app.active_session_id().map(str::to_owned);
    app.ssh_setup = Some(SshSetup::new(app.active_view, Stage::Pick(picker, source)));
}

// Resume resets the actor to Ask. Reject duplicates before the request leaves this tab.
fn check_resume(app: &AppView, operation: Operation) -> Result<()> {
    if let Operation::Resume(id) = operation {
        ensure!(
            super::ctx::find_agent_id_by_session_id(&app.agents, &id.to_string()).is_none(),
            "This session is already open"
        );
    }
    Ok(())
}

/// Purpose: Avoid a partial snapshot or a copy of the wrong tab.
/// Input: The active view. Output: A stable ID. Background processes stay on the source.
fn source_session(app: &AppView) -> Result<Uuid> {
    let agent = app.active_agent().context("Open a saved session first")?;
    ensure!(
        agent.active_subagent.is_none(),
        "Return to the parent chat first"
    );
    // A review runs on a separate child even when its parent is idle.
    ensure!(
        agent
            .review_chat
            .as_ref()
            .is_none_or(|chat| !chat.borrow().busy),
        "Wait for the review answer or stop the question before you portal"
    );
    ensure!(
        agent.prompt_input_mode != crate::app::agent_view::PromptInputMode::Remember
            && !matches!(
                agent.active_modal,
                Some(crate::views::modal::ActiveModal::RememberNoteReview { .. })
            ),
        "Finish or cancel the memory note before you portal"
    );
    ensure!(
        !app.reconnect_pending
            && agent.session.state.is_idle()
            && !agent.wake_turn_active()
            && !agent.session.loading_replay
            && !agent.session.model_switch_pending
            && agent.permission_queue.is_empty()
            && agent.pending_elicitation.is_none()
            && agent.shared_queue.is_empty()
            && agent.session.pending_prompts.is_empty(),
        "Wait for the current turn and queued prompts before you portal"
    );
    app.active_session_id()
        .context("No saved session yet")?
        .parse()
        .context("Expected a session UUID")
}

pub(in crate::app) fn finish_login(app: &mut AppView, result: Result<String>) {
    match result {
        Ok(message) => report(app, &message),
        Err(e) => report(app, &format!("SSH failed. {e:#}")),
    }
}

/// Purpose: Bind consent to the original tab and source conversation.
/// Input: An event for the setup dialog. Output: At most one retry of the original command.
pub(in crate::app) fn setup_input(
    app: &mut AppView,
    event: &crossterm::event::Event,
) -> InputOutcome {
    let Some(choice) = app.ssh_setup.as_mut().and_then(|panel| panel.input(event)) else {
        return InputOutcome::Unchanged;
    };
    if matches!(choice, Choice::Changed) {
        return InputOutcome::Changed;
    }
    let panel = app.ssh_setup.take().unwrap();
    if matches!(choice, Choice::Dismiss) {
        return InputOutcome::Changed;
    }
    let same_source = match &panel.stage {
        Stage::Pick(_, source) => source.as_deref() == app.active_session_id(),
        Stage::Confirm(request, _)
        | Stage::Failed(request, ..)
        | Stage::Credentials(request, _) => match request.operation {
            Operation::Portal(id) | Operation::Return(id) => source_session(app).ok() == Some(id),
            _ => true,
        },
        Stage::Busy(..) => false,
    };
    if app.active_view != panel.origin || !same_source {
        report(app, "The original session changed. Try /ssh again.");
        return InputOutcome::Changed;
    }
    if let Choice::Run(args) = choice {
        return InputOutcome::Action(Action::Ssh(args));
    }
    let (mut request, approved) = match panel.stage {
        Stage::Credentials(mut request, mut prompt) => {
            request.model_consent = match (choice, prompt.action) {
                (Choice::CopyKey, Remedy::Copy(consent)) => Some(consent),
                (Choice::Accept, Remedy::CodexLogin(connection)) => {
                    app.pending_ssh_login = Some(connection);
                    prompt.action = Remedy::SignIn;
                    app.ssh_setup = Some(SshSetup::new(
                        panel.origin,
                        Stage::Credentials(request, prompt),
                    ));
                    return InputOutcome::Changed;
                }
                (Choice::Accept, Remedy::Unverified) => {
                    Some(Consent::unchecked(&request.host, prompt.model))
                }
                (Choice::Accept, _) => None,
                _ => return InputOutcome::Unchanged,
            };
            (request, None)
        }
        Stage::Confirm(request, setup) => (request, Some(setup.source)),
        // Once import succeeds, another transfer would create a duplicate chat.
        Stage::Failed(request, Progress::Opening(id), _) => {
            let action = match request.operation {
                Operation::Return(_) => {
                    Action::LoadSession(id.to_string(), Some(request.local_dir), false)
                }
                Operation::Portal(_) => Action::Ssh(format!("resume {} {id}", request.host)),
                _ => unreachable!(),
            };
            return InputOutcome::Action(action);
        }
        Stage::Failed(request, ..) => (request, None),
        _ => return InputOutcome::Unchanged,
    };
    if let Err(error) = check_resume(app, request.operation) {
        report(app, &error.to_string());
        return InputOutcome::Changed;
    }
    request.approved = approved;
    let progress = match approved {
        Some(Source::Local) => Progress::Installing(0),
        Some(Source::Release) => Progress::Downloading,
        None => Progress::Checking,
    };
    app.ssh_setup = Some(SshSetup::new(
        panel.origin,
        Stage::Busy(request.clone(), progress),
    ));
    app.pending_ssh = Some(request);
    InputOutcome::Changed
}

fn report(app: &mut AppView, message: &str) {
    if let Some(agent) = super::ctx::get_active_agent_mut(app) {
        agent.scrollback.push_block(RenderBlock::system(message));
    } else if matches!(app.active_view, ActiveView::Welcome) && !app.screen_mode.is_minimal() {
        // Keep the reconnect command and session IDs available until dismissal.
        super::status::dispatch_show_release_notes(
            app,
            "SSH".into(),
            message.replace('\n', "\n\n"),
        );
    } else {
        app.show_toast(message);
    }
}

/// Purpose: Tie one SSH child to its tab. A closed tab drops the pipes, not the leader.
/// Input: The original local folder and session. Output: A route back after detach.
pub(in crate::app) struct Link {
    local_dir: std::path::PathBuf,
    source: Option<Uuid>,
    previous: ActiveView,
    generation: Uuid,
    _guard: tokio_util::sync::DropGuard,
}

pub(in crate::app) enum Event {
    Progress(Progress),
    Ready(Request, Result<Response>),
    Incoming(AgentId, Uuid, Option<AcpClientMessage>),
}

/// Purpose: Prepare the destination while the local event loop continues to draw.
/// Input: A queued request. Output: A completion event. Login alone needs the terminal.
pub(in crate::app) fn start(app: &mut AppView, events: &UnboundedSender<Event>) -> bool {
    let Some(request) = app.pending_ssh.take() else {
        return false;
    };
    app.ssh_busy = Some(app.active_view);
    let local = app.acp_tx.clone();
    let events = events.clone();
    if request.approved.is_none() {
        app.ssh_setup = Some(SshSetup::new(
            app.active_view,
            Stage::Busy(request.clone(), Progress::Checking),
        ));
    }
    tokio::spawn(async move {
        let progress = events.clone();
        let result = backend::open(request.clone(), local, move |stage| {
            let _ = progress.send(Event::Progress(stage));
        })
        .await;
        let _ = events.send(Event::Ready(request, result));
    });
    true
}

/// Purpose: Reject stale connections and events from a previous binding of the tab.
/// Input: A tagged SSH event. Output: Effects for the existing UI.
pub(in crate::app) fn receive(
    app: &mut AppView,
    event: Event,
    events: &UnboundedSender<Event>,
) -> Vec<Effect> {
    match event {
        Event::Progress(progress) => {
            if let Some(panel) = &mut app.ssh_setup
                && let Stage::Busy(_, stage) = &mut panel.stage
            {
                *stage = progress;
            }
            vec![]
        }
        Event::Ready(mut request, result) => {
            // Consent is valid for one attempt. A retry must ask again.
            request.model_consent = None;
            let origin = app.ssh_busy.take();
            let panel = app.ssh_setup.take();
            let result = result.and_then(|response| {
                if let Response::Message(message) = response {
                    report(app, &message);
                    return Ok(vec![]);
                }
                ensure!(
                    origin == Some(app.active_view),
                    "The active tab changed. Try /ssh again."
                );
                match response {
                    Response::Sessions(rows) => {
                        show_picker(app, Picker::sessions(&request.host, rows));
                    }
                    Response::NeedsSetup(setup) => {
                        app.ssh_setup = Some(SshSetup::new(
                            app.active_view,
                            Stage::Confirm(request.clone(), setup),
                        ));
                    }
                    Response::NeedsCredential(prompt) => {
                        app.ssh_setup = Some(SshSetup::new(
                            app.active_view,
                            Stage::Credentials(request.clone(), prompt),
                        ));
                    }
                    Response::Login(connection) => app.pending_ssh_login = Some(connection),
                    Response::Attached(session) => {
                        return install(app, request.clone(), *session, events);
                    }
                    Response::Message(_) => unreachable!(),
                }
                Ok(vec![])
            });
            result.unwrap_or_else(|e| {
                if origin == Some(app.active_view)
                    && let Some(Stage::Busy(_, progress)) = panel.map(|panel| panel.stage)
                {
                    app.ssh_setup = Some(SshSetup::new(
                        app.active_view,
                        Stage::Failed(request, progress, format!("{e:#}")),
                    ));
                } else {
                    report(app, &format!("SSH failed. {e:#}"));
                }
                vec![]
            })
        }
        Event::Incoming(id, generation, msg) => {
            let Some(agent) = app.agents.get(&id) else {
                return vec![];
            };
            if agent
                .ssh_link
                .as_ref()
                .is_none_or(|link| link.generation != generation)
            {
                return vec![];
            }
            if let Some(msg) = msg {
                handle_message(app, id, msg);
            } else if let Some(action) = detach(app, id) {
                return super::dispatch(action, app);
            }
            vec![]
        }
    }
}

/// Purpose: Change the backend in place for portals. Open a tab for new and resumed sessions.
/// Input: A prepared session, with optional SSH pipes. Output: Updated session registrations.
fn install(
    app: &mut AppView,
    request: Request,
    session: Attached,
    events: &UnboundedSender<Event>,
) -> Result<Vec<Effect>> {
    let previous = app.active_view;
    let mut effects = Vec::new();
    ensure!(
        !app.agents
            .values()
            .any(|a| a.session.session_id.as_ref() == Some(&session.id)),
        "This session is already open"
    );
    let id = match request.operation {
        Operation::Portal(source) | Operation::Return(source) => {
            ensure!(source_session(app)? == source, "The source session changed");
            let agent = app.active_agent().unwrap();
            if agent.ssh_link.is_none() {
                effects.push(Effect::UnregisterActiveSession {
                    session_id: agent.session.session_id.clone().unwrap(),
                });
            }
            agent.session.id
        }
        _ => super::session::lifecycle::create_session_at(app, None, session.cwd.clone(), false).0,
    };
    let agent = app.agents.get_mut(&id).unwrap();
    agent.subagent_views.clear();
    agent.session.bg_tasks.clear();
    agent.session.bg_tool_call_to_task.clear();
    agent.session.scheduled_tasks.clear();
    agent.session.tracker = crate::acp::tracker::AcpUpdateTracker::new();
    agent.session.tracker.set_session_cwd(&session.cwd);
    agent.session.is_worktree = false;
    agent.session.yolo_mode = false;
    agent.session.auto_mode = false;
    // A portal imports a fresh session. Only the destination can confirm Plan mode.
    agent.plan_mode_active = false;
    agent.plan_mode_pending = None;
    agent.deferred_session_mode = None;
    agent.deferred_permission_mode = None;
    agent.agents_modal = None;
    agent.session.prompt_history_loading = false;
    agent.session.available_tools = None;
    agent.session.deferred_model_switch = None;
    let host = session.stream.as_ref().map(|_| request.host.clone());
    agent.set_session_location(&session.cwd, host);
    agent.attach_to_new_actor(session.tx);
    effects.extend(agent.bind_session_id(session.id.clone()));
    agent.session.models = match session.models {
        Some(models) => Some(models).into(),
        None if session.stream.is_some() => Default::default(),
        None => app.models.clone(),
    };
    agent.scheduler_background_loops =
        crate::app::effects::parse_session_scheduler_background_loops(session.meta.as_ref());
    let mut replay = Vec::new();
    let registry = agent.prompt.slash_controller.registry_mut();
    if let Some(stream) = session.stream {
        registry.use_remote_ssh_menu();
        agent.close_hub_browser();
        // A late refresh can still update the read marks of a suspended browser.
        if let Some(saved) = &mut agent.suspended_for_minimal {
            saved.hub = None;
        }
        agent.session.available_commands = session.commands;
        let generation = Uuid::new_v4();
        agent.ssh_link = Some(Link {
            local_dir: request.local_dir,
            source: match request.operation {
                Operation::Portal(source) => Some(source),
                _ => None,
            },
            previous,
            generation,
            _guard: stream.guard,
        });
        replay = stream.replay;
        let mut rx = stream.rx;
        let events = events.clone();
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if events
                    .send(Event::Incoming(id, generation, Some(msg)))
                    .is_err()
                {
                    return;
                }
            }
            let _ = events.send(Event::Incoming(id, generation, None));
        });
    } else {
        registry.use_local_ssh_menu();
        agent.session.available_commands = app.bootstrap_acp_commands.clone();
        agent.ssh_link = None;
        effects.push(Effect::RegisterActiveSession {
            session_id: session.id.clone(),
            cwd: session.cwd.display().to_string(),
        });
    }
    agent.session.available_commands_generation += 1;
    if matches!(
        app.current_ui.permission_mode.as_deref(),
        Some("always-approve" | "auto")
    ) {
        app.current_ui.permission_mode = Some("ask".into());
    }
    let resume = matches!(request.operation, Operation::Resume(_));
    if resume {
        agent.begin_replay_window();
    }
    for msg in replay {
        handle_message(app, id, msg);
    }
    if resume {
        let agent = app.agents.get_mut(&id).unwrap();
        agent.session.loading_replay = false;
        agent.arm_late_replay_grace();
        if let Some(pid) =
            crate::app::effects::parse_session_load_running_prompt_id(session.meta.as_ref())
            && agent.should_adopt_running_prompt(&pid)
        {
            agent.adopt_running_prompt(pid);
        }
    }
    effects.push(Effect::RefreshAvailableCommands {
        agent_id: id,
        session_id: session.id,
    });
    if matches!(request.operation, Operation::Return(_)) {
        app.show_toast("Back on this computer");
    } else {
        app.show_toast(&format!("Connected to {}", request.host));
    }
    Ok(effects)
}

/// Purpose: Do not accept global settings, local file or terminal operations from a remote.
/// Input: The owning tab and a message. Output: Session-scoped UI updates only.
fn handle_message(app: &mut AppView, id: AgentId, msg: AcpClientMessage) {
    let Some(agent) = app.agents.get_mut(&id) else {
        return;
    };
    let owns = |sid: &str| {
        agent
            .session
            .session_id
            .as_ref()
            .is_some_and(|s| s.0.as_ref() == sid)
            || agent.subagent_views.contains_key(sid)
            || agent.review_chat_for_child(sid).is_some()
    };
    let scoped = |params: &str| {
        serde_json::from_str::<serde_json::Value>(params)
            .ok()
            .is_some_and(|v| {
                v.get("sessionId")
                    .or_else(|| v.get("session_id"))
                    .and_then(|id| id.as_str())
                    .is_some_and(owns)
            })
    };
    match msg {
        AcpClientMessage::ExtNotification(n)
            if n.request.method.as_ref() == "x.ai/models/update" =>
        {
            crate::app::acp_handler::handle_ssh_models_update(&n.request, agent);
            let _ = n.response_tx.send(Ok(()));
            return;
        }
        AcpClientMessage::SessionNotification(ref n) if owns(n.request.session_id.0.as_ref()) => {}
        AcpClientMessage::RequestPermission(ref n) if owns(n.request.session_id.0.as_ref()) => {}
        AcpClientMessage::ExtNotification(ref n) if scoped(n.request.params.get()) => {}
        AcpClientMessage::ExtMethod(ref n) if scoped(n.request.params.get()) => {}
        _ => {
            match msg {
                AcpClientMessage::ExtNotification(n) => {
                    let _ = n.response_tx.send(Ok(()));
                }
                AcpClientMessage::SessionNotification(n) => {
                    let _ = n.response_tx.send(Ok(()));
                }
                _ => {}
            }
            return;
        }
    }
    crate::app::acp_handler::handle(msg, app);
}

/// Purpose: Release only the SSH client. A detached leader continues to own background jobs.
/// Input: The remote tab. Output: A local view and the reconnect command.
fn detach(app: &mut AppView, id: AgentId) -> Option<Action> {
    let agent = app.agents.get(&id)?;
    let link = agent.ssh_link.as_ref()?;
    let previous = link.previous;
    let source = link.source;
    let folder = link.local_dir.clone();
    let host = agent.ssh_host.as_ref()?;
    let sid = agent.session.session_id.as_ref()?;
    let message = format!("Detached. Reconnect with /ssh resume {host} {sid}");
    super::session::modal::remove_agent_and_cleanup(app, id);
    if app.active_view == ActiveView::Agent(id) {
        if let ActiveView::Agent(other) = previous
            && app.agents.contains_key(&other)
        {
            super::switch_to_agent(app, other, super::SwitchCause::Picker);
        } else {
            super::ctx::show_welcome(app);
        }
    }
    if app.active_view == ActiveView::Welcome && source.is_some() {
        app.show_toast(&message);
    } else {
        report(app, &message);
    }
    if let Some(source) = source
        && app.active_view == ActiveView::Welcome
    {
        return Some(Action::LoadSession(source.to_string(), Some(folder), false));
    }
    None
}

/// Purpose: Route each session action independently of keyboard focus.
/// Input: An effect and all tabs. Output: The owning session's channel or the local service.
pub(in crate::app) fn sender<'a>(app: &'a AppView, effect: &Effect) -> &'a AcpAgentTx {
    use Effect::*;
    let sid = match effect {
        BackgroundSubagents { session_id }
        | TogglePlanMode { session_id }
        | QueueClear { session_id }
        | SetContextWindow { session_id, .. }
        | FetchChanges { session_id, .. }
        | ChangesAction { session_id, .. }
        | SendPrompt { session_id, .. }
        | SendBashCommand { session_id, .. }
        | CancelTurn { session_id, .. }
        | Compact { session_id, .. }
        | KillBgTask { session_id, .. }
        | KillSubagent { session_id, .. }
        | DeleteScheduledTask { session_id, .. }
        | DemoteToBackground { session_id, .. }
        | SwitchModel { session_id, .. }
        | SendPromptBlocks { session_id, .. }
        | SendPromptNow { session_id, .. }
        | QueueRemove { session_id, .. }
        | QueueReorder { session_id, .. }
        | QueueEdit { session_id, .. }
        | QueueHoldEdit { session_id, .. }
        | QueueReleaseEdit { session_id, .. }
        | QueueInterject { session_id, .. }
        | ApplyInitialModes { session_id, .. }
        | SetSessionMode { session_id, .. }
        | SetModeThenPrompt { session_id, .. }
        | FetchSessionAgentName { session_id, .. }
        | FetchMcpsList { session_id, .. }
        | McpAuthTrigger { session_id, .. }
        | McpSetupSubmit { session_id, .. }
        | FetchHooksList { session_id, .. }
        | FetchPluginsList { session_id, .. }
        | HooksAction { session_id, .. }
        | PluginsAction { session_id, .. }
        | FetchMarketplaceList { session_id, .. }
        | CheckMarketplaceUpdates { session_id, .. }
        | FetchPluginCtaCatalog { session_id, .. }
        | FetchSkillsList { session_id, .. }
        | FetchWorkflowsList { session_id, .. }
        | ToggleSkill { session_id, .. }
        | MarketplaceAction { session_id, .. }
        | InstallPluginFromCta { session_id, .. }
        | ReloadPluginsForCta { session_id, .. }
        | FetchPluginCtaMcps { session_id, .. }
        | RetryPluginCtaMcps { session_id, .. }
        | UpsertMcpServer { session_id, .. }
        | DeleteMcpServer { session_id, .. }
        | ToggleMcpServer { session_id, .. }
        | ToggleMcpTool { session_id, .. }
        | ShareSession { session_id, .. }
        | ShowSessionInfo { session_id, .. }
        | ShowContextInfo { session_id, .. }
        | SendFeedback { session_id, .. }
        | RewriteMemoryNote { session_id, .. }
        | RefreshAvailableCommands { session_id, .. }
        | SendBtw { session_id, .. }
        | SendRecap { session_id, .. }
        | SendInterject { session_id, .. }
        | RenameSession { session_id, .. }
        | ResetSessionTitle { session_id, .. }
        | FetchRewindPoints { session_id, .. }
        | RewindExecute { session_id, .. }
        | FetchSessionUsage { session_id, .. }
        | PersistPermissionMode {
            session_id: Some(session_id),
            ..
        } => session_id.0.as_ref(),
        FetchPromptHistory { session_id, .. }
        | FetchShellSuggestions {
            session_id: Some(session_id),
            ..
        }
        | FetchPromptSuggestion {
            session_id: Some(session_id),
            ..
        } => session_id.as_str(),
        AskReviewChat { request, .. } => request.session_id.as_str(),
        // Picker and roster deletes belong to the local service, even with an open SSH tab.
        DeleteSession {
            source, session_id, ..
        } if source == "current" => session_id.as_str(),
        _ => return &app.acp_tx,
    };
    for agent in app.agents.values() {
        if agent.ssh_link.is_some()
            && (agent
                .session
                .session_id
                .as_ref()
                .is_some_and(|id| id.0.as_ref() == sid)
                || agent.subagent_views.contains_key(sid))
        {
            return &agent.session.acp_tx;
        }
    }
    &app.acp_tx
}
