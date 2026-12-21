//! Purpose: Expose SSH operations in the command menu.
//! Input: Slash arguments. Output: An SSH action for the active terminal.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::app::actions::Action;
use crate::slash::command::{AppCtx, ArgItem, CommandExecCtx, CommandResult, SlashCommand};

pub const USAGE: &str = "/ssh [new] HOST [DIR] · /ssh portal HOST [DIR] · /ssh local · /ssh detach\n\
    /ssh list HOST · /ssh resume HOST ID · /ssh new local · /ssh check|install|login HOST";

const HOST_COMMANDS: &[(&str, &str)] = &[
    ("new", "Start a new session on HOST or local"),
    ("portal", "Copy this conversation to HOST [DIR]"),
    ("list", "List recent sessions on HOST"),
    ("resume", "Reconnect with HOST and session ID"),
    ("check", "Check the installation on HOST"),
    ("install", "Install or update the SSH backend on HOST"),
    ("login", "Sign in with a device code on HOST"),
];

/// Purpose: Reuse the host list across keystrokes. Keep remote menus local to the return path.
/// Input: The terminal role. Output: Available commands and host names.
#[derive(Default)]
pub struct SshCommand {
    remote: bool,
    hosts: Mutex<Option<(Instant, Vec<String>)>>,
}

impl SshCommand {
    pub(crate) fn remote() -> Self {
        Self {
            remote: true,
            ..Self::default()
        }
    }
}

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

    fn args_required(&self) -> bool {
        true
    }

    fn suggest_args(&self, _: &AppCtx, query: &str) -> Option<Vec<ArgItem>> {
        if self.remote {
            let items = [
                ("local", "Continue this chat on your computer"),
                ("new local", "Start a new local session"),
                (
                    "detach",
                    "Leave work on the server and return to the local tab",
                ),
            ];
            return Some(
                items
                    .into_iter()
                    .filter(|(name, _)| name.starts_with(query) && *name != query)
                    .map(|(name, help)| ArgItem::new(name, name, name, help))
                    .collect(),
            );
        }
        let mut cache = self.hosts.lock().expect("SSH host cache poisoned");
        if cache
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(2))
        {
            *cache = Some((Instant::now(), crate::ssh::hosts::configured()));
        }
        suggestions(query, &cache.as_ref()?.1)
    }

    fn run(&self, _: &mut CommandExecCtx, args: &str) -> CommandResult {
        CommandResult::Action(Action::Ssh(args.trim().into()))
    }
}

/// Purpose: Offer aliases only in the host position. Preserve the verb on completion.
/// Input: The text after /ssh and the configured names. Output: Menu rows.
/// Note: A space at the end of a row keeps the prompt open for the next argument.
fn suggestions(query: &str, hosts: &[String]) -> Option<Vec<ArgItem>> {
    let (verb, partial) = match query.split_once(char::is_whitespace) {
        Some((verb, rest)) if HOST_COMMANDS.iter().any(|(name, _)| *name == verb) => {
            (verb, rest.trim_start())
        }
        Some(_) => return None,
        None => ("", query),
    };
    if partial.contains(char::is_whitespace)
        || partial == "local"
        || matches!(query, "help" | "back" | "detach")
    {
        return None;
    }
    let mut items = Vec::new();
    let prefix = if verb.is_empty() {
        String::new()
    } else {
        format!("{verb} ")
    };
    let suffix = if verb == "resume" { " " } else { "" };
    for host in hosts {
        if host == "local" || (verb.is_empty() && is_reserved(host)) {
            continue;
        }
        // Leave a complete destination intact even if it also prefixes a longer alias.
        if host.eq_ignore_ascii_case(partial) {
            return None;
        }
        if host
            .get(..partial.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(partial))
        {
            let name = format!("{prefix}{host}");
            items.push(ArgItem::new(
                host,
                &name,
                format!("{name}{suffix}"),
                "SSH host",
            ));
        }
    }
    if verb.is_empty() {
        for &(name, help) in HOST_COMMANDS {
            let row = ArgItem::new(name, name, format!("{name} "), help);
            if name == query {
                return Some(vec![row]);
            }
            if name.starts_with(query) {
                items.push(row);
            }
        }
    }
    if matches!(verb, "" | "new") && "local".starts_with(partial) {
        let name = format!("{prefix}local");
        items.push(ArgItem::new(
            "local",
            &name,
            &name,
            "Start a new local session",
        ));
    }
    (!items.is_empty()).then_some(items)
}

fn is_reserved(host: &str) -> bool {
    matches!(host, "help" | "back" | "detach" | "local")
        || HOST_COMMANDS.iter().any(|(name, _)| *name == host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::model_state::ModelState;
    use crate::slash::registry::CommandRegistry;
    use crate::slash::{SlashController, SlashState};
    use std::sync::Arc;

    #[test]
    fn ssh_menu_filters_the_host_and_preserves_the_verb() {
        let command = SshCommand {
            hosts: Mutex::new(Some((Instant::now(), vec!["mini".into(), "work".into()]))),
            ..SshCommand::default()
        };
        let registry = CommandRegistry::new(vec![Arc::new(command)]);
        let mut ctrl = SlashController::new(registry, ".".into());
        let state = SlashState::default();
        let models = ModelState::default();
        for (text, expected) in [
            ("/ssh ", "mini"),
            ("/ssh portal mi", "portal mini"),
            ("/ssh check mi", "check mini"),
            ("/ssh resume wo", "resume work "),
        ] {
            ctrl.refresh(&state, text, text.len(), &models);
            let snap = state.snapshot();
            assert_eq!(snap.selection().unwrap().insert_text, expected);
        }
        ctrl.registry_mut().use_remote_ssh_menu();
        ctrl.refresh(&state, "/ssh ", 5, &models);
        let snap = state.snapshot();
        let rows: Vec<_> = snap
            .matches
            .iter()
            .map(|row| row.display.as_str())
            .collect();
        assert_eq!(rows, ["local", "new local", "detach"]);
    }

    #[test]
    fn ssh_aliases_complete_only_host_arguments() {
        let hosts = ["mini", "mini-lab", "portal", "local"].map(String::from);
        let rows = suggestions("", &hosts).unwrap();
        assert_eq!(rows[0].insert_text, "mini");
        assert_eq!(rows[1].insert_text, "mini-lab");
        assert_eq!(rows.iter().filter(|row| row.display == "portal").count(), 1);
        assert_eq!(
            suggestions("portal", &hosts).unwrap()[0].insert_text,
            "portal "
        );
        for &(verb, _) in HOST_COMMANDS {
            let query = format!("{verb} mi");
            let rows = suggestions(&query, &hosts).unwrap();
            assert_eq!(rows[0].display, "mini");
            assert_eq!(rows[0].insert_text.trim(), format!("{verb} mini"));
            assert_eq!(rows[0].insert_text.ends_with(' '), verb == "resume");
        }
        assert_eq!(
            suggestions("new l", &hosts).unwrap()[0].insert_text,
            "new local"
        );
        for query in [
            "mini",
            "check mini",
            "mini path",
            "new mini ",
            "resume mini id",
            "user@box",
        ] {
            assert!(suggestions(query, &hosts).is_none(), "{query}");
        }
    }
}
