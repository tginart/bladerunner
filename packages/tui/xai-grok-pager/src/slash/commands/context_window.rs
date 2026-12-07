//! Purpose: Let the user choose a context window advertised by the active model.
//! Input: The model catalog, active session, and positive token-count argument.
//! Output: A validated model-switch action or a command error.

use crate::app::actions::Action;
use crate::slash::command::{AppCtx, ArgItem, CommandExecCtx, CommandResult, SlashCommand};

pub struct ContextWindowCommand;

impl SlashCommand for ContextWindowCommand {
    fn name(&self) -> &str {
        "context-window"
    }
    fn description(&self) -> &str {
        "Set the context window for the current model"
    }
    fn usage(&self) -> &str {
        "/context-window <size>"
    }
    fn takes_args(&self) -> bool {
        true
    }
    fn args_required(&self) -> bool {
        true
    }
    fn session_scoped(&self) -> bool {
        true
    }
    fn arg_placeholder(&self) -> Option<&str> {
        Some("<size>")
    }

    fn visible(&self, ctx: &AppCtx) -> bool {
        has_selectable_windows(&ctx.models.context_window_options())
    }

    /// Purpose: Show supported context sizes with the active choice and model default.
    /// Input: The current model catalog and argument query.
    /// Output: Selectable context rows, or no rows for a fixed-window model.
    fn suggest_args(&self, ctx: &AppCtx, _args_query: &str) -> Option<Vec<ArgItem>> {
        let options = ctx.models.context_window_options();
        if !has_selectable_windows(&options) {
            return None;
        }

        let active = ctx.models.get_context_window();
        let default = ctx
            .models
            .current
            .as_ref()
            .and_then(|id| ctx.models.model_default_window(id));

        Some(window_arg_items(&options, active, default, |label, _| {
            label.to_string()
        }))
    }

    /// Purpose: Validate a supported size before the session receives a context change.
    /// Input: The active session and the requested context-size token.
    /// Output: A scoped context action or a short command error.
    fn run(&self, ctx: &mut CommandExecCtx, args: &str) -> CommandResult {
        let Some(model_id) = ctx.models.current.clone() else {
            return CommandResult::Error("No active model".into());
        };

        // A switch queued before the session starts does not carry the window
        if ctx.session_id.is_none() {
            return CommandResult::Error("No active session yet; retry once it starts".into());
        }

        let options = ctx.models.context_window_options();
        if !has_selectable_windows(&options) {
            return CommandResult::Error("current model has no selectable context windows".into());
        }

        let supported = |separator: &str| {
            options
                .iter()
                .map(|&w| format_window(w))
                .collect::<Vec<_>>()
                .join(separator)
        };

        let trimmed = args.trim();
        if trimmed.is_empty() {
            let current = ctx
                .models
                .get_context_window()
                .map(|w| format!(" (current: {})", format_window(w)))
                .unwrap_or_default();
            return CommandResult::Error(format!(
                "Usage: /context-window <{}>{current}",
                supported("|")
            ));
        }

        match supported_window(trimmed, &options) {
            Some(window) => CommandResult::Action(Action::SetContextWindow {
                model_id,
                effort: ctx.models.reasoning_effort,
                window,
                scope: crate::app::actions::ModelSwitchScope::SessionOnly,
            }),
            None => CommandResult::Error(unknown_window_error(trimmed, &options)),
        }
    }
}

fn has_selectable_windows(options: &[u64]) -> bool {
    options.len() > 1
}

/// Resolves a user token to one of the supported windows.
pub(crate) fn supported_window(token: &str, options: &[u64]) -> Option<std::num::NonZeroU64> {
    parse_window_token(token)
        .filter(|window| options.contains(window))
        .and_then(std::num::NonZeroU64::new)
}

/// Returns a short label such as `256k` for `256000`. `1048576` stays a raw count.
pub(crate) fn format_window(window: u64) -> String {
    if window >= 1_000_000 && window.is_multiple_of(1_000_000) {
        format!("{}m", window / 1_000_000)
    } else if window >= 1_000 && window.is_multiple_of(1_000) {
        format!("{}k", window / 1_000)
    } else {
        window.to_string()
    }
}

/// Accepts the short label (`256k`, `1m`, case-insensitive) or the raw token count.
pub(crate) fn parse_window_token(token: &str) -> Option<u64> {
    let token = token.to_ascii_lowercase();
    if let Some(thousands) = token.strip_suffix('k') {
        return thousands.parse::<u64>().ok()?.checked_mul(1_000);
    }
    if let Some(millions) = token.strip_suffix('m') {
        return millions.parse::<u64>().ok()?.checked_mul(1_000_000);
    }
    token.parse().ok()
}

/// Window rows for the `/context-window` and `/model` pickers.
pub(crate) fn window_arg_items(
    options: &[u64],
    active: Option<u64>,
    default: Option<u64>,
    insert_text_for: impl Fn(&str, u64) -> String,
) -> Vec<ArgItem> {
    options
        .iter()
        .enumerate()
        .map(|(idx, &window)| {
            let label = format_window(window);
            let active_suffix = if active == Some(window) {
                " (active)"
            } else {
                ""
            };
            let default_prefix = if default == Some(window) {
                "Default • "
            } else {
                ""
            };
            // The letter prefix keeps catalog order. The matcher sorts ties alphabetically
            let sort_prefix = char::from(b'a' + idx.min(25) as u8);
            let insert_text = insert_text_for(&label, window);
            ArgItem {
                display: format!("{label}{active_suffix}"),
                match_text: format!("{sort_prefix} {insert_text}"),
                insert_text,
                description: format!("{default_prefix}{window} tokens"),
                locked: false,
                action_id: None,
                hidden: false,
            }
        })
        .collect()
}

pub(crate) fn unknown_window_error(token: &str, options: &[u64]) -> String {
    let offered = options
        .iter()
        .map(|&w| format_window(w))
        .collect::<Vec<_>>()
        .join(", ");
    format!("unknown context window '{token}'; use one of: {offered}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tokens_are_positive_supported_and_overflow_checked() {
        assert_eq!(parse_window_token("256K"), Some(256000));
        assert_eq!(parse_window_token("1m"), Some(1000000));
        assert_eq!(
            supported_window("256k", &[128000, 256000]).unwrap().get(),
            256000
        );
        for invalid in ["0", "-1", "512k", "18446744073709551615m"] {
            assert!(
                supported_window(invalid, &[128000, 256000]).is_none(),
                "{invalid}"
            );
        }
    }
}
