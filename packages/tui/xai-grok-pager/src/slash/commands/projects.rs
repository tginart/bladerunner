/*
Purpose: Toggle the project sidebar in a full-screen chat.
Input: The slash command context.
Output: A local action for the pager.
*/

use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand};
use crate::slash::{ModeSupport, Remedy};

pub struct ProjectsCommand;

impl SlashCommand for ProjectsCommand {
    fn name(&self) -> &str {
        "projects"
    }

    fn description(&self) -> &str {
        "Toggle the project sidebar to start, switch, pin or hide chats"
    }

    fn usage(&self) -> &str {
        "/projects"
    }

    fn session_scoped(&self) -> bool {
        true
    }

    fn mode_support(&self) -> ModeSupport {
        ModeSupport::FullscreenOnly(Remedy::SwitchMode {
            why: "the project sidebar needs the fullscreen TUI",
        })
    }

    fn run(&self, _ctx: &mut CommandExecCtx, _args: &str) -> CommandResult {
        CommandResult::Action(Action::ToggleProjects)
    }
}
