//! `/agents` opens the agent and persona editor. `/config-agents` is an alias.

use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand};

/// Open the agents modal listing all agent definitions.
pub struct ConfigAgentsCommand;

impl SlashCommand for ConfigAgentsCommand {
    fn name(&self) -> &str {
        "agents"
    }

    fn aliases(&self) -> &[&str] {
        &["config-agents"]
    }

    fn description(&self) -> &str {
        "Manage agents and personas"
    }

    fn usage(&self) -> &str {
        "/agents"
    }

    fn run(&self, _ctx: &mut CommandExecCtx, _args: &str) -> CommandResult {
        CommandResult::Action(Action::OpenConfigAgentsModal(None))
    }
}
