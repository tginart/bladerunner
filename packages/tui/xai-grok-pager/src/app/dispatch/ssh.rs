//! Purpose: Route SSH commands to the local terminal or the remote leader.
//! Input: A command and the active tab. Output: A deferred connection or a session action.

use anyhow::{Context, Result, bail, ensure};
use uuid::Uuid;

use crate::app::actions::{Action, Effect};
use crate::app::app_view::{ActiveView, AppView};
use crate::scrollback::block::RenderBlock;
use crate::slash::commands::ssh::USAGE;
use crate::ssh::{Operation, Outcome, Request, ReturnRequest, request_return};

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

/// Purpose: Bind both folders and the source session before the terminal changes hands.
/// Input: The current terminal and shell-quoted arguments.
/// Output: A local action or one request for the event loop.
fn route(app: &mut AppView, args: &str) -> Result<Option<Action>> {
    let words = shlex::split(args).context("Unclosed quote in /ssh")?;
    let args: Vec<_> = words.iter().map(String::as_str).collect();
    if matches!(args.as_slice(), [] | ["help"]) {
        report(app, USAGE);
        return Ok(None);
    }
    if let Some(client) = &app.ssh_client {
        let token = client.token;
        match args.as_slice() {
            ["detach"] => {
                if let Some(id) = app.active_session_id() {
                    request_return(token, ReturnRequest::Detach(id.parse()?))?;
                }
            }
            ["local"] | ["back"] | ["portal", "local"] => {
                request_return(token, ReturnRequest::Portal(source_session(app)?))?;
            }
            ["new", "local"] => request_return(token, ReturnRequest::New)?,
            _ => bail!("On the server use /new, /ssh local, /ssh new local or /ssh detach."),
        }
        return Ok(Some(Action::Quit));
    }
    ensure!(app.pending_ssh.is_none(), "SSH connection already pending");
    let (operation, host, dir) = match args.as_slice() {
        ["new", "local"] | ["local"] => return Ok(Some(Action::NewSession)),
        ["check", host] => (Operation::Check, host, None),
        ["install", host] => (Operation::Install, host, None),
        ["login", host] => (Operation::Login, host, None),
        ["list", host] => (Operation::List, host, None),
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
    let local_dir = app
        .active_agent()
        .map_or_else(|| app.cwd.clone(), |a| a.session.cwd.clone());
    app.pending_ssh = Some(Request {
        operation,
        host: (*host).into(),
        remote_dir: dir.map(|dir| (*dir).into()),
        local_dir,
    });
    Ok(None)
}

/// Purpose: Avoid a partial snapshot or a copy of the wrong tab.
/// Input: The active view. Output: A stable ID. Background processes stay on the source.
fn source_session(app: &AppView) -> Result<Uuid> {
    let agent = app.active_agent().context("Open a saved session first")?;
    ensure!(
        agent.active_subagent.is_none(),
        "Return to the parent chat first"
    );
    ensure!(
        !app.reconnect_pending
            && agent.session.state.is_idle()
            && !agent.wake_turn_active()
            && !agent.session.loading_replay
            && !agent.session.model_switch_pending
            && agent.shared_queue.is_empty()
            && agent.session.pending_prompts.is_empty(),
        "Wait for the current turn and queued prompts before you portal"
    );
    app.active_session_id()
        .context("No saved session yet")?
        .parse()
        .context("Expected a session UUID")
}

pub(in crate::app) fn finish(app: &mut AppView, result: Result<Outcome>) -> Option<Action> {
    match result {
        Ok(Outcome::New) => return Some(Action::NewSession),
        Ok(Outcome::Load(id, dir)) => {
            return Some(Action::LoadSession(id.to_string(), Some(dir), false));
        }
        Ok(Outcome::Message(message)) => report(app, &message),
        Err(e) => report(app, &format!("SSH failed. {e:#}")),
    }
    None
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
