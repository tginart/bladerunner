//! Purpose: Open the latest progress report for the current session.
//! Input: The /progress command. Output: A local action without a model call.

use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand};
use crate::slash::{ModeSupport, Remedy};

pub struct ProgressCommand;

impl SlashCommand for ProgressCommand {
    fn name(&self) -> &str {
        "progress"
    }

    fn description(&self) -> &str {
        "Show the agent's latest task progress and ETA"
    }

    fn usage(&self) -> &str {
        "/progress"
    }

    fn session_scoped(&self) -> bool {
        true
    }

    fn mode_support(&self) -> ModeSupport {
        ModeSupport::FullscreenOnly(Remedy::SwitchMode {
            why: "the progress window needs fullscreen",
        })
    }

    fn run(&self, _ctx: &mut CommandExecCtx, _args: &str) -> CommandResult {
        CommandResult::Action(Action::ShowTaskProgress)
    }
}
