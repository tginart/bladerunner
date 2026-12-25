use std::sync::Arc;

use super::super::acp_session::SessionActor;

impl SessionActor {
    pub(crate) fn named_workflow_snapshot(
        &self,
    ) -> (
        crate::session::workflow::registry::WorkflowRegistry,
        Vec<crate::session::workflow::registry::WorkflowListing>,
    ) {
        crate::session::workflow::registry::workflow_snapshot(Some(std::path::Path::new(
            self.session_info.cwd.as_str(),
        )))
    }

    pub(crate) async fn launch_named_workflow(
        self: &Arc<Self>,
        registry: &crate::session::workflow::registry::WorkflowRegistry,
        name: &str,
        input: &str,
    ) -> String {
        let resolved = match registry.resolve_by_name(name) {
            Ok(r) => r,
            Err(e) => return format!("Workflow '{name}' unavailable: {e}"),
        };
        let (payload, agent_budget) = match parse_launch_budget(input) {
            Ok(args) => args,
            Err(message) => return message,
        };
        let (args, objective) = parse_named_workflow_args(payload, &resolved.meta.description);
        let spec = crate::session::workflow::manager::LaunchSpec {
            objective,
            args,
            agent_budget,
            resume_run_id: None,
        };
        let launched = self
            .workflow_manager
            .lock()
            .await
            .launch_with_context(resolved, spec, &self.chat_state_handle)
            .await;
        match launched {
            Ok((run_id, outcome_rx)) => {
                let (display, objective) = self
                    .workflow_tracker()
                    .await
                    .lock()
                    .get(&run_id)
                    .map(|r| (r.name.clone(), r.objective.clone()))
                    .unwrap_or_else(|| (name.to_string(), String::new()));
                let command_line = if input.trim().is_empty() {
                    format!("/{name}")
                } else {
                    format!("/{name} {}", input.trim())
                };
                self.push_workflow_launch_reminder(
                    &display,
                    &run_id,
                    &objective,
                    &command_line,
                    false,
                );
                tokio::spawn(async move {
                    if let Ok(outcome) = outcome_rx.await {
                        tracing::info!(run_id, ?outcome, "named workflow finished");
                    }
                });
                format!(
                    "Workflow '{display}' started in the background. Watch it in /workflows; \
                     the result lands here when it finishes."
                )
            }
            Err(e) => format!("Could not start workflow '{name}': {e}"),
        }
    }

    /// Purpose: Start the built-in `n-shot` workflow for `/n-shot <N> <prompt>`.
    /// Input: The number of shots, the prompt for each shot, and the raw command args.
    /// Output: The message to show to the user.
    /// Note: The run continues in the background. Its completion wakes this session.
    pub(crate) async fn launch_n_shot(self: &Arc<Self>, n: u64, prompt: &str, raw: &str) -> String {
        let resolved = match crate::session::workflow::registry::resolve_by_name("n-shot", None) {
            Ok(r) => r,
            Err(e) => return format!("n-shot workflow unavailable: {e}"),
        };
        let spec = crate::session::workflow::manager::LaunchSpec {
            objective: prompt.to_string(),
            args: serde_json::json!({ "n": n, "prompt": prompt }),
            agent_budget: None,
            resume_run_id: None,
        };
        let launched = self
            .workflow_manager
            .lock()
            .await
            .launch_with_context(resolved, spec, &self.chat_state_handle)
            .await;
        let (run_id, outcome_rx) = match launched {
            Ok(launched) => launched,
            Err(e) => return format!("Could not start n-shot: {e}"),
        };
        let display = self
            .workflow_tracker()
            .await
            .lock()
            .get(&run_id)
            .map(|r| r.name.clone())
            .unwrap_or_else(|| "n-shot".to_string());
        self.push_workflow_launch_reminder(
            &display,
            &run_id,
            prompt,
            &format!("/n-shot {raw}"),
            false,
        );
        tokio::spawn(async move {
            if let Ok(outcome) = outcome_rx.await {
                tracing::info!(run_id, ?outcome, "n-shot finished");
            }
        });
        format!(
            "Forked this conversation into {n} shots, each in its own git worktree. They run \
             in the background; this session compares them when all finish. Reopen the \
             side-by-side view with /shots."
        )
    }

    pub(crate) async fn manage_workflow_run(self: &Arc<Self>, run_id: &str, op: &str) -> String {
        use crate::session::workflow::tracker::WorkflowRunStatus;

        const USAGE: &str = "Usage: /workflow list, /workflow runs, /workflow <name> [args] to launch, or \
                             /workflow <op> [name] (also `/workflow <name> <op>`) to manage \
                             a run — ops: pause, resume, stop, save.";
        if op.is_empty() {
            return USAGE.to_string();
        }

        if op == "list" {
            return self.named_workflow_snapshot().0.describe();
        }
        let (run_id, requested_budget) = if op == "resume" {
            match parse_resume_args(run_id) {
                Ok(args) => args,
                Err(message) => return message,
            }
        } else {
            (run_id, None)
        };
        let matches: Vec<(String, WorkflowRunStatus, String)> = {
            let tracker = self.workflow_tracker().await;
            let tracker = tracker.lock();
            let all: Vec<_> = tracker
                .list()
                .iter()
                .filter(|r| r.run_id.starts_with(run_id) || r.name.starts_with(run_id))
                .map(|r| (r.run_id.clone(), r.status, r.name.clone()))
                .collect();
            if op == "runs" && !all.is_empty() {
                return all
                    .iter()
                    .map(|(_, status, name)| format!("{name} ({})", status.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            narrow_run_matches(all, run_id, op)
        };
        let (full_id, status, name) = match matches.as_slice() {
            [] if run_id.is_empty() => {
                return "No workflow runs in this session yet.".to_string();
            }
            [] => return format!("No workflow run matches '{run_id}'."),
            [one] => one.clone(),
            many => {
                let rows: Vec<String> = many
                    .iter()
                    .map(|(_, status, name)| format!("  {name} ({})", status.as_str()))
                    .collect();
                return format!(
                    "Several runs could be '{op}' — pick one by name:\n{}\n(/workflow {op} <name>)",
                    rows.join("\n")
                );
            }
        };
        let id_suffix = format!(" {name}");

        match op {
            "pause" => {
                if status != WorkflowRunStatus::Active {
                    return format!("Run '{name}' is not active (status: {}).", status.as_str());
                }
                self.workflow_manager.lock().await.pause(&full_id);
                format!("Paused {name}. /workflow resume{id_suffix} to continue.")
            }
            "stop" => {
                if status.is_terminal() {
                    return format!(
                        "Run '{name}' is already finished (status: {}).",
                        status.as_str()
                    );
                }
                self.workflow_manager.lock().await.cancel(&full_id);
                format!("Stopped {name}.")
            }
            "resume" => {
                if status == WorkflowRunStatus::Active {
                    return format!("Run '{name}' is already running.");
                }
                if !status.is_resumable() {
                    return format!(
                        "Run '{name}' cannot be resumed (status: {}). Start a new run instead.",
                        status.as_str()
                    );
                }
                if status == WorkflowRunStatus::BudgetLimited && requested_budget.is_none() {
                    let (used, limit) = {
                        let tracker = self.workflow_tracker().await;
                        let tracker = tracker.lock();
                        let run = tracker.get(&full_id);
                        (
                            run.as_ref().map_or(0, |r| r.agents_used),
                            run.as_ref().and_then(|r| r.agent_budget),
                        )
                    };
                    let previous_cap = limit.unwrap_or_default().max(used);
                    let limit = limit.map_or_else(String::new, |l| format!("/{l}"));
                    if previous_cap >= xai_workflow::MAX_AGENT_BUDGET {
                        return format!(
                            "Run '{name}' exhausted the maximum agent budget ({used}{limit} agents) \
                             and cannot be resumed. Start a new run instead."
                        );
                    }
                    let suggested = previous_cap
                        .saturating_add(64)
                        .min(xai_workflow::MAX_AGENT_BUDGET);
                    return format!(
                        "Run '{name}' exhausted its agent budget ({used}{limit} agents). \
                         Continue with a higher cap via /workflow resume {name} --agent-budget {suggested}."
                    );
                }
                let (script, args) = {
                    let manager = self.workflow_manager.lock().await;
                    (
                        manager.script_copy_for(&full_id),
                        manager.args_copy_for(&full_id),
                    )
                };
                let Some(script) = script else {
                    return format!("No persisted script for '{name}'; cannot resume.");
                };
                let resolved = match crate::session::workflow::registry::resolve_inline(script) {
                    Ok(r) => r,
                    Err(e) => return format!("Persisted script invalid: {e}"),
                };
                let objective = {
                    let tracker = self.workflow_tracker().await;
                    tracker
                        .lock()
                        .get(&full_id)
                        .map(|r| r.objective.clone())
                        .unwrap_or_default()
                };
                let objective_echo = objective.clone();
                let spec = crate::session::workflow::manager::LaunchSpec {
                    objective,
                    args,
                    agent_budget: requested_budget,
                    resume_run_id: Some(full_id.clone()),
                };
                match self
                    .workflow_manager
                    .lock()
                    .await
                    .launch_with_context(resolved, spec, &self.chat_state_handle)
                    .await
                {
                    Ok((rid, outcome_rx)) => {
                        tokio::spawn(async move {
                            if let Ok(outcome) = outcome_rx.await {
                                tracing::info!(run_id = rid, ?outcome, "resumed workflow finished");
                            }
                        });
                        self.push_workflow_launch_reminder(
                            &name,
                            &full_id,
                            &objective_echo,
                            &format!("/workflow resume {name}"),
                            true,
                        );
                        format!("Resumed {name} from its journal.")
                    }
                    Err(e) => format!("Could not resume '{name}': {e}"),
                }
            }
            "save" => {
                let Some(script) = self.workflow_manager.lock().await.script_copy_for(&full_id)
                else {
                    return format!("No persisted script for '{name}'; nothing to save.");
                };
                let definition_name =
                    match crate::session::workflow::registry::resolve_inline(script.clone()) {
                        Ok(resolved) => resolved.meta.name,
                        Err(error) => return format!("Could not save workflow '{name}': {error}"),
                    };
                if definition_name != name {
                    return format!(
                        "Save is disabled for run '{name}': it is a duplicate-run display handle, \
                         while the script is still named '{definition_name}'. Choose a new unique \
                         meta.name and save the script under that name instead."
                    );
                }
                if crate::session::workflow::registry::BUILTIN_WORKFLOWS
                    .iter()
                    .any(|builtin| builtin.name == definition_name)
                {
                    return format!(
                        "Save is disabled for built-in workflow '{definition_name}', which is \
                         already runnable. To customize it, create a copy with a new unique \
                         meta.name."
                    );
                }
                match crate::session::workflow::registry::save_project_workflow(
                    std::path::Path::new(self.session_info.cwd.as_str()),
                    &definition_name,
                    &script,
                ) {
                    Ok(path) => format!(
                        "Saved workflow '{definition_name}' to {} — runnable by name from now on.",
                        path.display()
                    ),
                    Err(e) => format!("Could not save workflow '{definition_name}': {e}"),
                }
            }
            other => format!("Unknown op '{other}'. {USAGE}"),
        }
    }
}

fn parse_agent_budget(value: &str) -> Result<u64, String> {
    let max = xai_workflow::MAX_AGENT_BUDGET;
    value
        .parse::<u64>()
        .ok()
        .filter(|count| (1..=max).contains(count))
        .ok_or_else(|| format!("--agent-budget requires an integer from 1 to {max}"))
}

/// Purpose: Strip a leading budget option and preserve the original text or JSON.
/// Input: The user input after the workflow name.
/// Output: The remaining input and an optional cumulative agent limit.
fn parse_launch_budget(input: &str) -> Result<(&str, Option<u64>), String> {
    let Some(tail) = input.trim_start().strip_prefix("--agent-budget") else {
        return Ok((input, None));
    };
    if !tail.starts_with(char::is_whitespace) {
        return Err("Usage: /workflow <name> --agent-budget N [args]".into());
    }
    let mut parts = tail.trim_start().splitn(2, char::is_whitespace);
    let budget = parse_agent_budget(parts.next().unwrap_or_default())?;
    Ok((parts.next().unwrap_or_default().trim_start(), Some(budget)))
}

/// Purpose: Accept an explicit increase to the cumulative agent budget.
/// Input: The selector and optional trailing flag from the resume command.
/// Output: A selector and a bounded agent count. The tracker checks the prior cap.
fn parse_resume_args(input: &str) -> Result<(&str, Option<u64>), String> {
    let Some((name, value)) = input.split_once("--agent-budget") else {
        return Ok((input, None));
    };
    let max = xai_workflow::MAX_AGENT_BUDGET;
    if (name.is_empty() || name.ends_with(char::is_whitespace))
        && value.starts_with(char::is_whitespace)
    {
        return Ok((name.trim(), Some(parse_agent_budget(value.trim())?)));
    }
    Err(format!(
        "Usage: /workflow resume [name] --agent-budget <1-{max}>"
    ))
}

pub(crate) fn parse_named_workflow_args(
    input: &str,
    description: &str,
) -> (serde_json::Value, String) {
    let input = input.trim();
    if input.is_empty() {
        return (serde_json::Value::Null, description.to_string());
    }
    if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(input) {
        let objective = map
            .get("objective")
            .or_else(|| map.get("query"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| input.to_string());
        return (serde_json::Value::Object(map), objective);
    }
    (
        serde_json::json!({ "query": input, "objective": input }),
        input.to_string(),
    )
}

type RunMatch = (
    String,
    crate::session::workflow::tracker::WorkflowRunStatus,
    String,
);

fn narrow_run_matches(mut all: Vec<RunMatch>, selector: &str, op: &str) -> Vec<RunMatch> {
    use crate::session::workflow::tracker::WorkflowRunStatus;
    if !selector.is_empty() {
        let exact: Vec<_> = all
            .iter()
            .filter(|(id, _, name)| id.as_str() == selector || name.as_str() == selector)
            .cloned()
            .collect();
        if !exact.is_empty() {
            all = exact;
        }
    }
    if all.len() > 1 {
        let applicable: Vec<_> = all
            .iter()
            .filter(|(_, status, ..)| match op {
                "pause" => *status == WorkflowRunStatus::Active,
                "resume" => status.is_resumable(),
                "stop" => !status.is_terminal(),
                _ => true,
            })
            .cloned()
            .collect();
        if applicable.len() == 1 {
            return applicable;
        }
    }
    all
}

#[cfg(test)]
mod run_match_tests {
    use super::narrow_run_matches;
    use crate::session::workflow::tracker::WorkflowRunStatus;

    fn run(id: &str, name: &str, status: WorkflowRunStatus) -> super::RunMatch {
        (id.to_string(), status, name.to_string())
    }

    #[test]
    fn workflow_budget_only_consumes_a_leading_flag() {
        use super::parse_launch_budget;
        let json = r#"{"query": "two  words"}"#;
        let input = format!("--agent-budget 8 {json}");
        assert_eq!(parse_launch_budget(&input).unwrap(), (json, Some(8)));
        assert_eq!(
            parse_launch_budget("--agent-budget 1").unwrap(),
            ("", Some(1))
        );
        let text = "explain --agent-budget 5";
        assert_eq!(parse_launch_budget(text).unwrap(), (text, None));
        for invalid in ["--agent-budget 0", "--agent-budget 1025", "--agent-budget"] {
            assert!(parse_launch_budget(invalid).is_err());
        }
    }

    #[test]
    fn workflow_resume_parses_only_bounded_explicit_budgets() {
        use super::parse_resume_args;
        assert_eq!(parse_resume_args("survey").unwrap(), ("survey", None));
        assert_eq!(
            parse_resume_args("survey --agent-budget 512").unwrap(),
            ("survey", Some(512))
        );
        for invalid in ["0", "1025", "", "3 extra", "-1"] {
            assert!(parse_resume_args(&format!("survey --agent-budget {invalid}")).is_err());
        }
    }

    #[test]
    fn exact_name_beats_prefix_of_uniquified_sibling() {
        let all = vec![
            run("wf_1", "deep-research", WorkflowRunStatus::Active),
            run("wf_2", "deep-research-2", WorkflowRunStatus::Active),
        ];
        let picked = narrow_run_matches(all, "deep-research", "stop");
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].2, "deep-research");
    }

    #[test]
    fn prefix_still_narrows_by_op_applicability() {
        let all = vec![
            run("wf_1", "deep-research", WorkflowRunStatus::Complete),
            run("wf_2", "deep-research-2", WorkflowRunStatus::Active),
        ];
        let picked = narrow_run_matches(all, "deep", "stop");
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].2, "deep-research-2");
    }

    #[test]
    fn empty_selector_with_single_applicable_run_resolves() {
        let all = vec![
            run("wf_1", "a", WorkflowRunStatus::Complete),
            run("wf_2", "b", WorkflowRunStatus::UserPaused),
        ];
        let picked = narrow_run_matches(all, "", "resume");
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].2, "b");
    }

    #[test]
    fn failed_run_is_applicable_for_resume_narrowing() {
        let all = vec![
            run("wf_1", "a", WorkflowRunStatus::Complete),
            run("wf_2", "b", WorkflowRunStatus::Failed),
        ];
        let picked = narrow_run_matches(all, "", "resume");
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].2, "b");
    }

    #[test]
    fn ambiguous_stays_ambiguous() {
        let all = vec![
            run("wf_1", "a", WorkflowRunStatus::Active),
            run("wf_2", "b", WorkflowRunStatus::Active),
        ];
        assert_eq!(narrow_run_matches(all, "", "stop").len(), 2);
    }
}
