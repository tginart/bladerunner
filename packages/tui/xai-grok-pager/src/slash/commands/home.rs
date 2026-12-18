//! `/home` -- exit the current session and return to the welcome screen.

use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand};

/// Exit the current session and return to the welcome screen.
pub struct HomeCommand;

impl SlashCommand for HomeCommand {
    fn name(&self) -> &str {
        "home"
    }

    fn aliases(&self) -> &[&str] {
        &["welcome"]
    }

    fn description(&self) -> &str {
        "Return to the welcome screen"
    }

    fn usage(&self) -> &str {
        "/home"
    }

    fn run(&self, _ctx: &mut CommandExecCtx, _args: &str) -> CommandResult {
        CommandResult::Action(Action::ExitSession)
    }
}

pub struct AssistantCommand(pub &'static str, pub &'static str, pub &'static str);

impl SlashCommand for AssistantCommand {
    fn name(&self) -> &str {
        self.0
    }
    fn description(&self) -> &str {
        self.1
    }
    fn usage(&self) -> &str {
        self.2
    }
    fn takes_args(&self) -> bool {
        true
    }
    fn run(&self, _: &mut CommandExecCtx, args: &str) -> CommandResult {
        let name = args.trim();
        let command = match self.0 {
            "assistants" | "chief" if name.is_empty() => "team",
            command => command,
        };
        CommandResult::Action(Action::Assistant(command, name.into()))
    }
}
