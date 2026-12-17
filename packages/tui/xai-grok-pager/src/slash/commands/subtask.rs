//! `/subtask` -- hand a task to a subagent.
//!
//! Purpose: Keep the command intact until the shell can delegate the task.
//! Input: The task text after `/subtask`.
//! Output: The same command text for the queue, Send Now, and the shell.
//! Note: The command does not gate on the subagent tool name. Toolsets use
//! different wire names for it (`task`, `Task`, `spawn_subagent`), and
//! `required_tools()` matches names exactly.

use agent_client_protocol as acp;

use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand};

const USAGE: &str = "/subtask <task>";

pub struct SubtaskCommand;

impl SlashCommand for SubtaskCommand {
    fn name(&self) -> &str {
        "subtask"
    }

    fn description(&self) -> &str {
        "Delegate a task to a subagent"
    }

    fn session_scoped(&self) -> bool {
        true
    }

    fn usage(&self) -> &str {
        USAGE
    }

    fn takes_args(&self) -> bool {
        true
    }

    fn args_required(&self) -> bool {
        true
    }

    fn arg_placeholder(&self) -> Option<&str> {
        Some("<task>")
    }

    fn run(&self, _ctx: &mut CommandExecCtx, args: &str) -> CommandResult {
        let task = args.trim();
        if task.is_empty() {
            return CommandResult::Message(format!("Usage: {USAGE}"));
        }
        let text = format!("/subtask {task}");
        CommandResult::InjectSkill {
            display_text: text.clone(),
            prompt_blocks: vec![acp::ContentBlock::Text(acp::TextContent::new(text))],
            display_as_skill: true,
            scheduled_task_preview: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::model_state::ModelState;
    use crate::app::bundle::BundleState;
    use crate::settings::PagerLocalSnapshot;

    fn run(args: &str) -> CommandResult {
        let models = ModelState::default();
        let bundle = BundleState::default();
        let mut ctx = CommandExecCtx {
            models: &models,
            session_id: None,
            bundle_state: &bundle,
            screen_mode: crate::app::ScreenMode::Inline,
            billing_surface_visible: true,
            usage_command_visible: true,
            pager_state: PagerLocalSnapshot::default(),
        };
        SubtaskCommand.run(&mut ctx, args)
    }

    #[test]
    fn empty_args_returns_usage() {
        for args in ["", "   "] {
            match run(args) {
                CommandResult::Message(msg) => assert!(msg.contains(USAGE), "got: {msg}"),
                other => panic!("expected usage message, got {other:?}"),
            }
        }
    }

    #[test]
    fn subtask_sends_the_display_text_to_the_shell() {
        match run("  refactor the auth flow\nkeep the tests  ") {
            CommandResult::InjectSkill {
                display_text,
                prompt_blocks,
                display_as_skill,
                scheduled_task_preview,
            } => {
                assert_eq!(
                    display_text,
                    "/subtask refactor the auth flow\nkeep the tests"
                );
                assert!(display_as_skill);
                assert!(scheduled_task_preview.is_none());
                let [acp::ContentBlock::Text(text)] = prompt_blocks.as_slice() else {
                    panic!("expected one text block, got {prompt_blocks:?}");
                };
                assert_eq!(text.text, display_text);
            }
            other => panic!("expected InjectSkill, got {other:?}"),
        }
    }
}
