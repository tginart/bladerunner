pub mod command;
pub mod http;

use std::time::Duration;

use crate::config::HookSpec;
use crate::event::HookEventEnvelope;
use serde::Deserialize;

use crate::result::{HookDecision, HttpInfo, StopHookOutcome};

/// How a hook's output is interpreted, per the event's [`GateKind`]: `Observe`
/// ignores output, `Tool` parses the allow/deny vocabulary, `Stop` the stop
/// vocabulary.
pub use crate::event::GateKind;

pub struct RunContext<'a> {
    pub session_id: &'a str,
    pub workspace_root: &'a str,
    pub process_scope: Option<xai_grok_tools::util::ProcessScope>,
}

impl RunContext<'_> {
    pub fn disabled(&self) -> crate::trust::DisabledHooks {
        crate::trust::DisabledHooks::current()
    }
}

/// Result of running a single hook (any handler type).
#[derive(Debug)]
pub enum HookRunnerResult {
    Decision(HookDecision),
    /// An allowed pre-tool hook replaced the target tool arguments.
    Rewrite(serde_json::Value),
    /// A confirmation or context-bearing pre-tool decision.
    PreToolUse {
        decision: HookDecision,
        updated_input: Option<serde_json::Value>,
        additional_context: Option<String>,
    },
    PostToolUse(crate::result::PostToolUseHookOutcome),
    Stop(StopHookOutcome),
    Success,
    /// Failed: the caller fails open.
    Failed(String),
}

/// JSON from `PreToolUse` gate hooks:
/// `{"decision": "allow" | "deny", "reason": "…"}`.
#[derive(Debug, Deserialize)]
pub(crate) struct GateHookJson {
    #[serde(default)]
    pub decision: String,
    #[serde(default, rename = "updatedInput")]
    pub updated_input: Option<serde_json::Value>,
    #[serde(default, rename = "hookSpecificOutput")]
    pub hook_specific_output: Option<PreToolSpecificOutput>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default, rename = "additionalContext")]
    pub additional_context: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct PreToolSpecificOutput {
    #[serde(default, rename = "hookEventName")]
    pub event: Option<String>,
    #[serde(default, rename = "permissionDecision")]
    pub decision: Option<String>,
    #[serde(default, rename = "permissionDecisionReason")]
    pub reason: Option<String>,
    #[serde(default, rename = "updatedInput")]
    pub updated_input: Option<serde_json::Value>,
    #[serde(default, rename = "additionalContext")]
    pub additional_context: Option<String>,
}

/*
Purpose: This function preserves restrictive decisions and validates a hook's argument rewrite.
Input: Parsed gate output, the hook name, and an optional fallback reason.
Output: A typed gate result. An invalid rewrite never removes an explicit ask.
*/
pub(crate) fn gate_json_to_result(
    mut json: GateHookJson,
    hook_name: &str,
    fallback_reason: Option<&str>,
) -> Result<HookRunnerResult, String> {
    let mut updated = json.updated_input.take();
    let mut context = json.additional_context.take();
    if let Some(specific) = json.hook_specific_output.take() {
        if specific
            .event
            .as_deref()
            .is_some_and(|event| event != "PreToolUse")
        {
            return Err("pre-tool output has a different hook event".into());
        }
        if let Some(decision) = specific.decision {
            // An explicit deny always wins over a simultaneous allow/rewrite.
            let priority = |value: &str| match value {
                "deny" => 3,
                "ask" => 2,
                "defer" => 1,
                _ => 0,
            };
            if priority(&decision) >= priority(&json.decision) {
                json.decision = decision;
            }
        }
        json.reason = json.reason.or(specific.reason);
        updated = specific.updated_input.or(updated);
        context = specific.additional_context.or(context);
    }
    if json.decision.is_empty() {
        if updated.is_some() || context.is_some() {
            json.decision = "allow".to_owned();
        } else {
            return Err("pre-tool output is missing a decision".into());
        }
    }
    let decision = gate_json_to_decision(json, hook_name, fallback_reason)?;
    if matches!(decision, HookDecision::Defer { .. }) {
        return Ok(HookRunnerResult::Decision(decision));
    }
    let additional_context = bounded_context(context);
    if matches!(decision, HookDecision::Ask { .. }) || additional_context.is_some() {
        if matches!(decision, HookDecision::Deny { .. }) {
            return Ok(HookRunnerResult::Decision(decision));
        }
        let updated_input = match updated {
            Some(value) if value.is_object() => Some(value),
            Some(_) if matches!(decision, HookDecision::Ask { .. }) => {
                tracing::warn!(
                    hook_name,
                    "ignored non-object updatedInput without removing the ask"
                );
                None
            }
            Some(_) => return Err("updatedInput must be an object".into()),
            None => None,
        };
        return Ok(HookRunnerResult::PreToolUse {
            decision,
            updated_input,
            additional_context,
        });
    }
    match (decision, updated) {
        (HookDecision::Allow, Some(value)) if value.is_object() => {
            Ok(HookRunnerResult::Rewrite(value))
        }
        (HookDecision::Allow, Some(_)) => Err("updatedInput must be an object".into()),
        (decision, _) => Ok(HookRunnerResult::Decision(decision)),
    }
}

/// Interpret a [`GateHookJson`] as a [`HookDecision`]. An unknown decision value
/// is an error so typos surface instead of failing open.
///
/// `fallback_reason` is the deny message when the JSON has no usable reason.
/// Command hooks pass the first stderr line. HTTP hooks have no stderr and
/// pass `None`.
pub(crate) fn gate_json_to_decision(
    json: GateHookJson,
    hook_name: &str,
    fallback_reason: Option<&str>,
) -> Result<HookDecision, String> {
    match json.decision.as_str() {
        "deny" => Ok(HookDecision::Deny {
            reason: json
                .reason
                .filter(|r| !r.trim().is_empty())
                .or_else(|| fallback_reason.map(str::to_string))
                .unwrap_or_else(|| format!("denied by hook '{hook_name}'")),
            hook_name: hook_name.to_string(),
        }),
        "allow" => Ok(HookDecision::Allow),
        "ask" => Ok(HookDecision::Ask {
            hook_name: hook_name.to_owned(),
            reason: bounded_context(json.reason.or_else(|| fallback_reason.map(str::to_owned))),
        }),
        "defer" => Ok(HookDecision::Defer {
            hook_name: hook_name.to_owned(),
        }),
        other => Err(format!(
            "unknown decision value '{other}' from hook '{hook_name}'"
        )),
    }
}

fn bounded_context(value: Option<String>) -> Option<String> {
    value
        .filter(|text| !text.trim().is_empty())
        .map(|text| crate::event::clip_text(&text, crate::event::MAX_HOOK_FEEDBACK_CHARS))
}

/*
Purpose: This structure parses model feedback after a tool has completed.
Input: Optional block feedback and additionalContext in a PostToolUse response.
Output: Typed feedback without output replacement or a new tool permission decision.
*/
#[derive(Debug, Default, Deserialize)]
pub(crate) struct PostToolUseHookJson {
    pub decision: Option<String>,
    pub reason: Option<String>,
    #[serde(default, rename = "hookSpecificOutput")]
    pub hook_specific_output: Option<PostToolUseSpecificOutput>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct PostToolUseSpecificOutput {
    #[serde(default, rename = "hookEventName")]
    pub event: Option<String>,
    #[serde(default, rename = "additionalContext")]
    pub additional_context: Option<String>,
}

/*
Purpose: This function translates a healthy hook response into bounded model feedback.
Input: A parsed PostToolUse response and its hook name.
Output: Feedback or a malformed-output error. A block cannot undo the completed tool.
*/
pub(crate) fn post_tool_use_json_to_outcome(
    json: PostToolUseHookJson,
    hook_name: &str,
) -> Result<crate::result::PostToolUseHookOutcome, String> {
    if json
        .hook_specific_output
        .as_ref()
        .and_then(|output| output.event.as_deref())
        .is_some_and(|event| event != "PostToolUse")
    {
        return Err("post-tool output has a different hook event".into());
    }
    let block_reason = match json.decision.as_deref() {
        Some("block") => bounded_context(json.reason)
            .or_else(|| Some(format!("Feedback from hook '{hook_name}'"))),
        Some("approve") | None => None,
        Some(other) => {
            return Err(format!(
                "unknown post-tool decision '{other}' from hook '{hook_name}'"
            ));
        }
    };
    Ok(crate::result::PostToolUseHookOutcome {
        block_reason,
        additional_context: bounded_context(
            json.hook_specific_output
                .and_then(|output| output.additional_context),
        ),
    })
}

/// JSON from `Stop`/`SubagentStop` gate hooks. All fields optional; one output
/// can combine several signals.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct StopHookJson {
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default, rename = "continue")]
    pub continue_: Option<bool>,
    #[serde(default, rename = "stopReason")]
    pub stop_reason: Option<String>,
    #[serde(default, rename = "hookSpecificOutput")]
    pub hook_specific_output: Option<StopHookSpecificOutputJson>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct StopHookSpecificOutputJson {
    #[serde(default, rename = "additionalContext")]
    pub additional_context: Option<String>,
}

/// Interpret a [`StopHookJson`] as a [`StopHookOutcome`].
///
/// `decision: "block"` requires a reason (a missing one falls back to a generic
/// message). `decision: "approve"` is a no-op; any other value is an error so
/// typos surface.
pub(crate) fn stop_json_to_outcome(
    json: StopHookJson,
    hook_name: &str,
) -> Result<StopHookOutcome, String> {
    let block_reason = match json.decision.as_deref() {
        Some("block") => Some(
            json.reason
                .filter(|reason| !reason.trim().is_empty())
                .unwrap_or_else(|| format!("Blocked by stop hook '{hook_name}'")),
        ),
        Some("approve") | None => None,
        Some(other) => {
            return Err(format!(
                "unknown decision value '{other}' from hook '{hook_name}'"
            ));
        }
    };
    Ok(StopHookOutcome {
        block_reason,
        additional_context: json
            .hook_specific_output
            .and_then(|output| output.additional_context)
            .filter(|context| !context.trim().is_empty()),
        force_stop: (json.continue_ == Some(false)).then_some(crate::result::StopOverride {
            reason: json.stop_reason,
        }),
    })
}

/// Each runner returns the result, wall-clock duration, and optional HTTP
/// metadata for enriched scrollback logging.
pub type HookRunOutput = (HookRunnerResult, Duration, Option<HttpInfo>);

pub async fn run_hook(
    spec: &HookSpec,
    envelope: &HookEventEnvelope,
    ctx: &RunContext<'_>,
    mode: GateKind,
) -> HookRunOutput {
    match spec.handler_type {
        crate::config::HandlerType::Command => {
            let (result, elapsed) = command::run_command_hook(spec, envelope, ctx, mode).await;
            (result, elapsed, None)
        }
        crate::config::HandlerType::Http => http::run_http_hook(spec, envelope, ctx, mode).await,
    }
}

#[cfg(test)]
mod rewrite_tests {
    use super::*;
    use serde_json::json;
    fn parse(value: serde_json::Value) -> Result<HookRunnerResult, String> {
        gate_json_to_result(serde_json::from_value(value).unwrap(), "fixture", None)
    }
    #[test]
    fn supported_rewrite_protocols_and_deny_precedence() {
        for value in [
            json!({"decision":"allow","updatedInput":{"x":1}}),
            json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","updatedInput":{"x":1}}}),
        ] {
            assert!(
                matches!(parse(value),Ok(HookRunnerResult::Rewrite(value)) if value == json!({"x":1}))
            );
        }
        assert!(matches!(
            parse(
                json!({"decision":"deny","updatedInput":{"x":1},"hookSpecificOutput":{"permissionDecision":"allow"}})
            ),
            Ok(HookRunnerResult::Decision(HookDecision::Deny { .. }))
        ));
        assert!(parse(json!({"decision":"allow","updatedInput":[]})).is_err());
        assert!(
            parse(json!({"hookSpecificOutput":{"hookEventName":"Stop","updatedInput":{}}}))
                .is_err()
        );
    }
}

#[cfg(test)]
mod outcome_tests {
    use super::*;
    use serde_json::json;

    fn gate(value: serde_json::Value) -> HookRunnerResult {
        gate_json_to_result(serde_json::from_value(value).unwrap(), "guard", None).unwrap()
    }

    #[test]
    fn ask_survives_conflicting_allow_and_invalid_rewrite() {
        for value in [
            json!({"decision":"ask","updatedInput":[],"hookSpecificOutput":{"permissionDecision":"allow"}}),
            json!({"decision":"allow","hookSpecificOutput":{"permissionDecision":"ask","permissionDecisionReason":"confirm"}}),
        ] {
            assert!(matches!(
                gate(value),
                HookRunnerResult::PreToolUse {
                    decision: HookDecision::Ask { .. },
                    ..
                }
            ));
        }
        assert!(matches!(
            gate(json!({"decision":"deny","hookSpecificOutput":{"permissionDecision":"ask"}})),
            HookRunnerResult::Decision(HookDecision::Deny { .. })
        ));
    }

    #[test]
    fn defer_contributes_no_rewrite_or_context() {
        assert!(matches!(
            gate(json!({"decision":"defer","updatedInput":{"x":1},"additionalContext":"ignored"})),
            HookRunnerResult::Decision(HookDecision::Defer { .. })
        ));
    }

    #[test]
    fn allow_can_carry_bounded_context_and_a_valid_rewrite() {
        let text = "界".repeat(crate::event::MAX_HOOK_FEEDBACK_CHARS + 10);
        let result = gate(
            json!({"decision":"allow","updatedInput":{"x":1},"hookSpecificOutput":{"additionalContext":text}}),
        );
        let HookRunnerResult::PreToolUse {
            updated_input,
            additional_context,
            ..
        } = result
        else {
            panic!("missing context");
        };
        assert_eq!(updated_input, Some(json!({"x":1})));
        assert!(
            additional_context.unwrap().chars().count()
                <= crate::event::MAX_HOOK_FEEDBACK_CHARS + 32
        );
    }

    #[test]
    fn post_tool_feedback_requires_the_correct_event_and_preserves_both_signals() {
        let parse =
            |value| post_tool_use_json_to_outcome(serde_json::from_value(value).unwrap(), "guard");
        let outcome = parse(json!({"decision":"block","reason":"fix this","hookSpecificOutput":{"hookEventName":"PostToolUse","additionalContext":"extra"}})).unwrap();
        assert_eq!(outcome.block_reason.as_deref(), Some("fix this"));
        assert_eq!(outcome.additional_context.as_deref(), Some("extra"));
        assert!(parse(json!({"decision":"deny","reason":"wrong vocabulary"})).is_err());
        assert!(parse(json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","additionalContext":"wrong event"}})).is_err());
    }
}
