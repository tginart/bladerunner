/*
Purpose: Open the session desktop through the fullscreen command registry.
Input: The command context for the current session.
Output: A browser action, or a screen-mode refusal from the registry.
*/

use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand};
use crate::slash::{ModeSupport, Remedy};

/// The session-scoped entry point for the desktop.
pub struct DesktopCommand;

impl SlashCommand for DesktopCommand {
    fn name(&self) -> &str {
        "desktop"
    }

    fn description(&self) -> &str {
        "Open or close this session’s terminal desktop"
    }

    fn usage(&self) -> &str {
        "/desktop"
    }

    fn session_scoped(&self) -> bool {
        true
    }

    fn mode_support(&self) -> ModeSupport {
        ModeSupport::FullscreenOnly(Remedy::SwitchMode {
            why: "the desktop needs the fullscreen TUI",
        })
    }

    fn run(&self, _ctx: &mut CommandExecCtx, _args: &str) -> CommandResult {
        CommandResult::Action(Action::ToggleDesktop)
    }
}
