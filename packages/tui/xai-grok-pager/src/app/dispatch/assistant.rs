//! Purpose: Manage the assistant roster without a terminal restart.
//! Input: A slash command or a choice on Home.
//! Output: An updated list, an open chat or a request for a leader connection.

use agent_client_protocol as acp;
use anyhow::{Context, Result, ensure};
use xai_acp_lib::{AcpAgentTx, acp_send};
use xai_grok_shell::assistant::{self, Assistant};
use xai_grok_shell::session::ExtMethodResult;

use crate::app::actions::{Action, Effect};
use crate::app::app_view::AppView;
use crate::scrollback::block::RenderBlock;

/// Purpose: Keep the target fixed while the pager connects to the leader.
/// Input: A validated user action. Output: One session to open or update.
pub(in crate::app) enum Handoff {
    Open {
        profile: Assistant,
        message: Option<String>,
    },
    Promote {
        id: String,
        name: String,
    },
    Demote {
        id: String,
        successor: String,
    },
}

/// Purpose: Keep the picker independent of the session and its permissions.
/// Input: A local action. Output: Immediate feedback or a deferred handoff.
pub(super) fn dispatch_assistant(app: &mut AppView, command: &str, name: &str) -> Vec<Effect> {
    let result = match command {
        "team" => {
            app.assistant_picker = Some(Default::default());
            refresh_picker(app)
        }
        "close" => {
            app.assistant_picker = None;
            Ok(vec![])
        }
        "chief" => assistant::designate(name).and_then(|()| {
            if app.active_agent().is_some() || app.assistant_picker.is_none() {
                app.show_toast(&format!("{name} is Chief of Staff."));
            }
            if app.assistant_picker.is_some() {
                return refresh_picker(app);
            }
            Ok(vec![])
        }),
        "retry" => assistant::service::start().map(|()| vec![]),
        _ => request_handoff(app, command, name),
    };
    app.assistant_home.error = None;
    app.assistant_home.invalidate();
    result.unwrap_or_else(|error| {
        report_error(app, error.to_string());
        vec![]
    })
}

fn refresh_picker(app: &mut AppView) -> Result<Vec<Effect>> {
    let profiles = assistant::list()?;
    app.assistant_picker.as_mut().unwrap().update(profiles);
    Ok(vec![])
}

pub(in crate::app) fn report_error(app: &mut AppView, error: String) {
    if let Some(picker) = &mut app.assistant_picker {
        picker.error = Some(error);
        return;
    }
    app.assistant_home.error = Some(error.clone());
    app.assistant_home.invalidate();
    super::ctx::with_active_agent(app, |agent| {
        agent
            .scrollback
            .push_block(RenderBlock::system(error.clone()));
    });
    app.show_toast(&error);
}

/// Purpose: Protect active work before a change of session owner.
/// Input: The command and its argument. Output: A request for the event loop.
fn request_handoff(app: &mut AppView, command: &str, name: &str) -> Result<Vec<Effect>> {
    ensure!(
        !app.assistant_incompatible,
        "The leader cannot preserve this terminal's launch flags. Resume without overrides first."
    );
    ensure!(
        !app.reconnect_pending && app.assistant_home.pending.is_none(),
        "Wait for the current connection first."
    );
    if !app.leader_mode {
        ensure!(
            app.agents.values().all(|a| a.session.state.is_idle()
                && !a.wake_turn_active()
                && !a.session.loading_replay
                && !a.session.model_switch_pending
                && !a.session.has_running_bg_tasks()
                && a.session.pending_prompts.is_empty()),
            "Finish active work before connecting to an assistant."
        );
    }
    let handoff = if matches!(command, "assistants" | "send-chief") {
        let profile = assistant::named(name)?;
        ensure!(
            app.assistant_picker.is_none() || profile.active,
            "That assistant is no longer active."
        );
        profile.check_folder()?;
        let message = (command == "send-chief").then(|| app.welcome_prompt.text().to_owned());
        if app.leader_mode || !profile.active {
            return open(app, profile, message);
        }
        Handoff::Open { profile, message }
    } else {
        let id = app
            .active_session_id()
            .context("Open a saved session first")?
            .to_owned();
        let agent = app.active_agent().context("No current agent")?;
        if command == "promote" && name.is_empty() && assistant::profile(&id)?.is_none() {
            anyhow::bail!("Give this assistant a name with /promote NAME.");
        }
        ensure!(
            agent.session.state.is_idle()
                && !agent.wake_turn_active()
                && !agent.session.loading_replay
                && !agent.session.model_switch_pending
                && agent.session.pending_prompts.is_empty(),
            "Wait for this session to finish work."
        );
        ensure!(
            !agent.session.has_running_bg_tasks(),
            "Finish or stop background tasks before changing the assistant role."
        );
        if command == "demote" {
            Handoff::Demote {
                id,
                successor: name.into(),
            }
        } else {
            Handoff::Promote {
                id,
                name: name.into(),
            }
        }
    };
    app.assistant_home.pending = Some(handoff);
    if let Some(agent) = super::ctx::get_active_agent_mut(app) {
        agent.show_toast_ticks("Connecting to assistants…", 10);
    }
    Ok(vec![])
}

/// Purpose: Reuse the open tab or load the saved session with its own permissions.
/// Input: The selected profile and an optional Home draft.
/// Output: Session effects. Only the original Chief can receive the draft.
pub(in crate::app) fn open(
    app: &mut AppView,
    profile: Assistant,
    message: Option<String>,
) -> Result<Vec<Effect>> {
    let current = assistant::named(&profile.name)?;
    ensure!(
        current.id == profile.id && current.generation == profile.generation,
        "Assistant changed. Reopen the list."
    );
    if message.is_some() {
        ensure!(
            current.active && current.chief,
            "Chief changed. Clear the draft to refresh Home."
        );
    }
    if current.active {
        assistant::service::start()?;
    }
    app.assistant_picker = None;
    let mut effects = super::dispatch(
        Action::LoadSession(current.id.clone(), Some(current.cwd), false),
        app,
    );
    if let Some(text) = message {
        ensure!(
            app.active_session_id() == Some(&current.id),
            "Could not open the Chief's chat."
        );
        app.welcome_prompt.set_text("");
        // The draft belongs to Home. Keep any draft already in the target chat.
        effects.extend(super::prompt::dispatch_send_prompt_inner(
            app, text, false, true, false,
        ));
    }
    Ok(effects)
}

impl Handoff {
    /// Purpose: Change the registry only after a leader connection succeeds.
    /// Input: The original tab. Output: The profile for the new session actor.
    pub(in crate::app) async fn apply(
        &self,
        app: &AppView,
        tx: &AcpAgentTx,
    ) -> Result<Option<Assistant>> {
        match self {
            Self::Open { .. } => Ok(None),
            Self::Demote { id, successor } => {
                ensure!(app.active_session_id() == Some(id), "Session changed");
                demote_on_leader(tx, id, successor).await.map(Some)
            }
            Self::Promote { id, name } => {
                ensure!(app.active_session_id() == Some(id), "Session changed");
                let agent = app.active_agent().context("No current agent")?;
                let cwd = assistant::profile(id)?
                    .map_or_else(|| agent.session.cwd.clone(), |a| a.original);
                assistant::promote(
                    id,
                    name,
                    &cwd,
                    agent.session.is_yolo(),
                    agent.session.is_auto(),
                )
                .map(Some)
            }
        }
    }
}

/// Purpose: Keep the current permission display until the leader releases the actor.
/// Input: The leader connection, the session ID and the successor name.
/// Output: The regular profile from the leader. Older leaders must refuse safely.
async fn demote_on_leader(tx: &AcpAgentTx, id: &str, successor: &str) -> Result<Assistant> {
    let profile = assistant::profile(id)?
        .filter(|a| a.active)
        .context("This is a regular session")?;
    let params = assistant::DemoteRequest {
        session_id: id.into(),
        generation: profile.generation,
        successor: successor.into(),
    };
    let request = acp::ExtRequest::new(
        assistant::DEMOTE_METHOD,
        serde_json::value::to_raw_value(&params)?.into(),
    );
    let reply = tokio::time::timeout(std::time::Duration::from_secs(5), acp_send(request, tx))
        .await
        .context("Timed out waiting for the leader to demote the assistant")?;
    if let Err(error) = &reply
        && error.code == acp::ErrorCode::MethodNotFound
    {
        anyhow::bail!("Restart the leader on the current version before demoting an assistant.");
    }
    let result: ExtMethodResult<Assistant> = serde_json::from_str(reply?.0.get())?;
    let restored = result.result.context("Leader did not confirm demotion")?;
    ensure!(
        restored.id == id && !restored.active && restored.generation == profile.generation + 1,
        "Assistant changed. Reopen it."
    );
    Ok(restored)
}
