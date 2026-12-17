//! Purpose: Transfer a saved conversation at an idle boundary.
//! Input: A slash command or Home selection. Output: A message or a relaunch.

use anyhow::{Context, Result, ensure};
use xai_grok_shell::assistant;

use crate::app::actions::{Action, Effect};
use crate::app::app_view::{AppView, AssistantRelaunch, ScreenModeRelaunch};
use crate::scrollback::block::RenderBlock;

pub(super) fn dispatch_assistant(app: &mut AppView, command: &str, name: &str) -> Vec<Effect> {
    if matches!(command, "team" | "choose" | "more" | "chief" | "retry") {
        let home = &mut app.assistant_home;
        let result = match command {
            "chief" => assistant::designate(name),
            "retry" => assistant::service::start(),
            "team" => {
                home.page = home.page.is_none().then_some(0);
                home.choosing = false;
                Ok(())
            }
            "choose" => {
                home.page = Some(0);
                home.choosing = !home.choosing;
                Ok(())
            }
            _ => {
                home.page = Some(home.page.unwrap_or(0) + 1);
                Ok(())
            }
        };
        if command == "chief" && result.is_ok() {
            home.choosing = false;
            home.page = None;
        }
        home.error = result.err().map(|e| e.to_string());
        home.invalidate();
        app.welcome_menu_index = None;
        app.welcome_prompt_focused = true;
        return vec![];
    }
    match change(app, command, name) {
        Ok(relaunch) => {
            app.relaunch = Some(relaunch);
            super::dispatch(Action::Quit, app)
        }
        Err(e) => {
            app.assistant_home.error = Some(e.to_string());
            app.assistant_home.invalidate();
            super::ctx::with_active_agent(app, |agent| {
                agent
                    .scrollback
                    .push_block(RenderBlock::system(e.to_string()));
            });
            if let Some(d) = app.dashboard.as_mut() {
                d.set_error_toast(&e.to_string());
            }
            vec![]
        }
    }
}

/// Purpose: Check the handoff before the terminal exits.
/// Input: Current session state. Output: A saved target for terminal reattachment.
fn change(app: &AppView, command: &str, name: &str) -> Result<ScreenModeRelaunch> {
    ensure!(
        !app.assistant_incompatible,
        "The leader cannot preserve this terminal's launch flags. Resume without overrides first."
    );
    ensure!(
        app.agents.values().all(|a| !a.session.state.is_busy()
            && !a.session.loading_replay
            && (app.leader_mode || !a.session.has_running_bg_tasks())),
        "Finish active work before switching the terminal to an assistant."
    );
    let target = if matches!(command, "assistants" | "send-chief") {
        let a = assistant::named(name)?;
        if command == "send-chief" {
            ensure!(
                a.active && a.chief,
                "Chief changed. Clear the draft to refresh Home."
            );
        }
        a.check_folder()?;
        a
    } else {
        let id = app
            .active_session_id()
            .context("Open a saved session first")?;
        let agent = app.active_agent().context("No current agent")?;
        if command == "demote" {
            let a = assistant::profile(id)?.context("This is a regular session")?;
            assistant::demote(id, name)?;
            a
        } else {
            ensure!(
                !agent.session.has_running_bg_tasks(),
                "Wait for background tasks to finish before promotion."
            );
            let cwd =
                assistant::profile(id)?.map_or_else(|| agent.session.cwd.clone(), |a| a.original);
            assistant::promote(
                id,
                name,
                &cwd,
                agent.session.is_yolo(),
                agent.session.is_auto(),
            )?
        }
    };
    Ok(ScreenModeRelaunch {
        minimal: app.screen_mode.is_minimal(),
        session_id: target.id,
        assistant: Some(AssistantRelaunch {
            name: target.name,
            activate: command == "promote",
            message: (command == "send-chief").then(|| app.welcome_prompt.text().to_owned()),
        }),
    })
}
