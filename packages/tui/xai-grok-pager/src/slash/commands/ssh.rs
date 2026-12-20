//! Purpose: Expose SSH operations in the command menu.
//! Input: Slash arguments. Output: An SSH action for the active terminal.

use crate::app::actions::Action;
use crate::slash::command::{AppCtx, ArgItem, CommandExecCtx, CommandResult, SlashCommand};

pub const USAGE: &str = "/ssh [new] HOST [DIR] · /ssh portal HOST [DIR] · /ssh local · /ssh detach\n\
    /ssh list HOST · /ssh resume HOST ID · /ssh new local · /ssh check|install|login HOST";

pub struct SshCommand;

impl SlashCommand for SshCommand {
    fn name(&self) -> &str {
        "ssh"
    }

    fn description(&self) -> &str {
        "Start, portal or reconnect to a remote session"
    }

    fn usage(&self) -> &str {
        USAGE
    }

    fn takes_args(&self) -> bool {
        true
    }

    fn suggest_args(&self, _: &AppCtx, query: &str) -> Option<Vec<ArgItem>> {
        let choices = [
            ("new", "Start a new session on HOST or local"),
            ("portal", "Copy this conversation to HOST [DIR]"),
            ("local", "Continue the remote chat on this computer"),
            (
                "detach",
                "Leave work on the server and return to the local tab",
            ),
            ("list", "List recent sessions on HOST"),
            ("resume", "Reconnect with HOST and session ID"),
            ("check", "Check the installation on HOST"),
            ("install", "Install Bladerunner on HOST if missing"),
            ("login", "Sign in with a device code on HOST"),
        ];
        let items: Vec<_> = choices
            .into_iter()
            .filter(|(name, _)| name.starts_with(query) && *name != query)
            .map(|(name, help)| ArgItem::new(name, name, name, help))
            .collect();
        (!items.is_empty()).then_some(items)
    }

    fn run(&self, _: &mut CommandExecCtx, args: &str) -> CommandResult {
        CommandResult::Action(Action::Ssh(args.trim().into()))
    }
}
