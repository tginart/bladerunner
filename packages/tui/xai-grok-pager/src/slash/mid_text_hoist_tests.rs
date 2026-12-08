use pretty_assertions::assert_eq;

use super::{contains_goal_command_token, hoist_mid_text_command};
use crate::acp::model_state::ModelState;
use crate::slash::SlashController;
use crate::slash::commands;
use crate::slash::registry::CommandRegistry;
use agent_client_protocol as acp;

fn builtins() -> CommandRegistry {
    CommandRegistry::new(commands::builtin_commands())
}

fn with_goal() -> CommandRegistry {
    let mut registry = builtins();
    registry.set_acp_commands(&[acp::AvailableCommand::new(
        "goal".to_string(),
        "Set a goal".to_string(),
    )]);
    registry
}

fn hoist(text: &str) -> Option<String> {
    hoist_mid_text_command(text, &builtins())
}

#[test]
fn hoists_first_btw_token_and_collapses_gap() {
    assert_eq!(
        Some("/btw explain the controller. what is a WBC".to_owned()),
        hoist("explain the controller. /btw what is a WBC")
    );
    assert_eq!(Some("/btw prose. q".to_owned()), hoist("prose. /btw   q"));
}

#[test]
fn token_at_end_trims_trailing_space() {
    assert_eq!(Some("/btw prose".to_owned()), hoist("prose /btw"));
    assert_eq!(Some("/btw prose".to_owned()), hoist("prose /btw   "));
}

#[test]
fn preserves_newline_before_token() {
    assert_eq!(
        Some("/btw line1\nq\nline2".to_owned()),
        hoist("line1\n/btw q\nline2")
    );
}

#[test]
fn second_token_stays_verbatim() {
    assert_eq!(Some("/btw a b /btw c".to_owned()), hoist("a /btw b /btw c"));
}

/// The caller keeps real leading invocations out; `[Image #1] /btw q` arrives here as ` /btw q`.
#[test]
fn leading_token_after_stripped_chip_hoists_in_place() {
    assert_eq!(Some("/btw q".to_owned()), hoist(" /btw q"));
    assert_eq!(Some("/btw q".to_owned()), hoist("/btw q"));
    assert_eq!(Some("/btw /nope hi q".to_owned()), hoist("/nope hi /btw q"));
}

#[test]
fn empty_question_is_none() {
    for text in ["/btw", " /btw", "/btw   "] {
        assert_eq!(None, hoist(text), "{text:?}");
    }
}

#[test]
fn punctuated_or_uppercase_token_misses() {
    for text in ["hi /btw, q", "hi /btw: q", "hi /BTW q"] {
        assert_eq!(None, hoist(text), "{text:?}");
    }
}

#[test]
fn path_and_url_slashes_miss() {
    for text in ["see docs/btw", "open https://x.ai/btw now"] {
        assert_eq!(None, hoist(text), "{text:?}");
    }
}

#[test]
fn non_opted_in_builtin_misses() {
    assert_eq!(None, hoist("great /compact go"));
}

#[test]
fn unknown_command_misses() {
    assert_eq!(None, hoist("hi /nope q"));
}

#[test]
fn detects_mid_text_goal_only_when_advertised() {
    let registry = with_goal();
    assert!(contains_goal_command_token("ctx\n/goal do it", &registry));
    assert!(contains_goal_command_token("please /goal now", &registry));
    assert!(contains_goal_command_token(
        "context /goal investigate /btw why",
        &registry
    ));
    assert!(contains_goal_command_token(
        "context /btw why /goal investigate",
        &registry
    ));
    assert!(!contains_goal_command_token(
        "please /compact now",
        &registry
    ));
    assert!(!contains_goal_command_token(
        "please /goal now",
        &builtins()
    ));
}

#[test]
fn composer_highlights_mid_text_btw() {
    let ctrl = SlashController::with_builtins(std::path::PathBuf::from("."));
    assert_eq!(
        ctrl.recognized_token_ranges("please /btw q", &ModelState::default()),
        vec![7..11]
    );
}
