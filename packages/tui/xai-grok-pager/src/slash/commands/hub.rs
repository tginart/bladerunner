//! Purpose: Route `/hub` to the browser or the shell.
//! Input: The command arguments and the screen mode.
//! Output: A browser action or a shell command.

use xai_grok_shell::session::hub::{HUB_USAGE, parse_open_args};

use crate::app::actions::Action;
use crate::slash::ModeSupport;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand};

pub struct HubCommand;

impl SlashCommand for HubCommand {
    fn name(&self) -> &str {
        "hub"
    }

    fn description(&self) -> &str {
        "Open this session's private hub"
    }

    fn usage(&self) -> &str {
        HUB_USAGE
    }

    fn mode_support(&self) -> ModeSupport {
        ModeSupport::Both
    }

    fn args_required(&self) -> bool {
        false
    }

    fn run(&self, ctx: &mut CommandExecCtx, args: &str) -> CommandResult {
        let args = args.trim();
        let (command, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
        if matches!(command, "" | "open") && !ctx.screen_mode.is_minimal() {
            let (hub, channel) = parse_open_args(rest);
            // Only a status-bar click should infer a project from memberships.
            return CommandResult::Action(Action::OpenHubBrowser {
                hub: Some(hub.to_string()),
                channel: channel.map(str::to_string),
            });
        }
        if args.is_empty() {
            CommandResult::PassThrough("/hub".to_string())
        } else {
            CommandResult::PassThrough(format!("/hub {args}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::ScreenMode;

    /// Purpose: Check hub selection in each screen mode.
    /// Input: Commands with and without a hub name or channel.
    /// Output: An explicit browser target or the original command for the shell.
    #[test]
    fn hub_opens_work_unless_the_user_names_a_project() {
        let mut ctx = CommandExecCtx {
            models: &Default::default(),
            session_id: None,
            bundle_state: &Default::default(),
            screen_mode: ScreenMode::Fullscreen,
            billing_surface_visible: false,
            usage_command_visible: false,
            pager_state: Default::default(),
        };
        for (args, expected_hub, expected_channel) in [
            ("", "@work", None),
            ("open", "@work", None),
            ("open #build", "@work", Some("#build")),
            ("open team", "team", None),
            ("open team #build", "team", Some("#build")),
            ("open #build team", "team", Some("#build")),
        ] {
            let CommandResult::Action(Action::OpenHubBrowser { hub, channel }) =
                HubCommand.run(&mut ctx, args)
            else {
                panic!("expected a hub browser for {args:?}");
            };
            assert_eq!(hub.as_deref(), Some(expected_hub));
            assert_eq!(channel.as_deref(), expected_channel);
        }
        assert!(matches!(
            HubCommand.run(&mut ctx, "join team"),
            CommandResult::PassThrough(text) if text == "/hub join team"
        ));
        ctx.screen_mode = ScreenMode::Minimal;
        assert!(matches!(
            HubCommand.run(&mut ctx, ""),
            CommandResult::PassThrough(text) if text == "/hub"
        ));
    }
}
