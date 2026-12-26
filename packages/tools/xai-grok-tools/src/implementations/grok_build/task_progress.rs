//! Purpose: Convert agent reports into one progress bar for the session.
//! Input: A task percentage or a step percentage and relative step weights.
//! Output: A complete snapshot for the terminal on each successful call.

mod eta;

pub use eta::ProgressTiming;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use xai_tool_runtime::{Tool, ToolCallContext, ToolError};

use crate::types::requirements::{Expr, ToolRequirement};
use crate::types::tool::{ToolKind, ToolNamespace};
use crate::types::tool_metadata::{ToolMetadata, shared_resources};

pub const TOOL_NAME: &str = "report_progress";
pub const MODE_KEY: &str = "bladerunner/progressBars";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProgressMode {
    #[default]
    Auto,
    OnRequest,
    Off,
}

impl ProgressMode {
    pub fn from_setting(value: &str) -> Self {
        match value {
            "off" => Self::Off,
            "on_request" => Self::OnRequest,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::OnRequest => "on_request",
            Self::Off => "off",
        }
    }

    pub fn instruction(self) -> Option<&'static str> {
        match self {
            Self::Auto => Some(
                "Use when requested or for long jobs with measurable milestones. \
                 Skip quick tasks, open-ended exploration and work already covered \
                 by a built-in progress bar.",
            ),
            Self::OnRequest => {
                Some("Use only if the user explicitly requests a progress bar for this task.")
            }
            Self::Off => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProgressStep {
    pub name: String,
    /// Positive relative effort or expected duration, in the same units for all steps.
    pub weight: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProgressInput {
    /// Short task title. Keep it unchanged across calls.
    pub title: String,
    /// With step, report only that step's completion (0–100). Each new step starts
    /// at 0. Without step, report the overall task percentage.
    #[schemars(range(min = 0, max = 100))]
    pub percent: u8,
    /// Seconds left for the whole job, including model calls and verification.
    /// Omit if unknown.
    pub eta_seconds: Option<u32>,
    /// Short description of the current activity or result.
    pub detail: Option<String>,
    /// For a weighted plan, send the ordered steps once with step=1.
    pub steps: Option<Vec<ProgressStep>>,
    /// One-based current step. All earlier steps count as complete.
    pub step: Option<usize>,
    /// Set true if work stopped before completion.
    #[serde(default)]
    pub stopped: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressReport {
    pub title: String,
    pub percent: u8,
    pub eta_seconds: Option<u32>,
    pub detail: Option<String>,
    pub step: Option<String>,
    pub stopped: bool,
}

impl ProgressReport {
    pub fn finished(&self) -> bool {
        self.percent == 100 || self.stopped
    }
}

impl xai_tool_runtime::ToolOutput for ProgressReport {}

#[derive(Debug, Default)]
pub struct ReportProgressTool;

impl ToolMetadata for ReportProgressTool {
    fn kind(&self) -> ToolKind {
        ToolKind::Plan
    }

    fn tool_namespace(&self) -> ToolNamespace {
        ToolNamespace::GrokBuild
    }

    fn description_template(&self) -> &str {
        "Show one task progress bar in the terminal. For a requested bar in a plan, \
         include step weights and estimated duration in the plan. Start the bar at 0 \
         when execution begins. Weight steps by expected effort. With steps, \
         the harness computes overall progress. Reset percent to 0 at the start \
         of EACH step. For example, after step 1 succeeds and before you run \
         step 2, send step=2 and percent=0. Advance only on observed results \
         from scripts, subagents or external events. Revise etaSeconds for the \
         whole job. Report 100 on the final step only after verification, or \
         stopped=true if blocked. This does not start work or change goals or todos."
    }

    fn requires_expr(&self) -> Expr<ToolRequirement> {
        Expr::True
    }

    fn is_read_only(&self) -> bool {
        true
    }
}

impl Tool for ReportProgressTool {
    type Args = ProgressInput;
    type Output = ProgressReport;

    fn id(&self) -> xai_tool_protocol::ToolId {
        xai_tool_protocol::ToolId::new(TOOL_NAME).expect("valid tool id")
    }

    fn description(
        &self,
        _: &xai_tool_runtime::ListToolsContext,
    ) -> xai_tool_types::ToolDescription {
        xai_tool_types::ToolDescription::new(TOOL_NAME, self.sanitized_description_template())
    }

    fn capabilities(&self) -> xai_tool_protocol::ToolCapabilities {
        xai_tool_protocol::ToolCapabilities {
            is_read_only: true,
            tool_scope: Some(xai_tool_protocol::ToolScope::Read),
            ..Default::default()
        }
    }

    async fn run(
        &self,
        ctx: ToolCallContext,
        input: ProgressInput,
    ) -> Result<ProgressReport, ToolError> {
        let resources = shared_resources(&ctx)?;
        let mut resources = resources.lock().await;
        let plan = resources.get_or_default::<ProgressPlan>();
        let report = plan.report(input).map_err(ToolError::invalid_arguments)?;
        let previous = resources.remove::<ProgressTiming>();
        if !report.finished() {
            resources.insert(ProgressTiming::observe(
                previous,
                &report,
                std::time::Instant::now(),
            ));
        }
        Ok(report)
    }
}

/// Purpose: Keep the current plan in the session so later reports can omit it.
/// Input: The title and steps from the first report.
/// Output: Relative weights for subsequent reports with the same title.
#[derive(Default)]
struct ProgressPlan {
    title: String,
    steps: Vec<ProgressStep>,
}

impl ProgressPlan {
    /// Purpose: Check a report before it can replace the active plan.
    /// Input: A direct report or a step report.
    /// Output: The overall percentage, current step and optional ETA.
    fn report(&mut self, input: ProgressInput) -> Result<ProgressReport, &'static str> {
        if input.title.trim().is_empty() || input.percent > 100 {
            return Err("Supply a task title and a percent from 0 to 100.");
        }
        let (percent, step) = if let Some(index) = input.step {
            let steps = match &input.steps {
                Some(steps) => steps,
                None if self.title == input.title => &self.steps,
                None => return Err("Supply steps with the first report for this title."),
            };
            let (overall, label) = weighted_progress(steps, index, input.percent)?;
            (overall, Some(label))
        } else if input.steps.is_some() {
            return Err("Supply the current step with steps, starting at 1.");
        } else {
            (input.percent, None)
        };
        if input.stopped && percent == 100 {
            return Err("A stopped task must be below 100%.");
        }
        let mut report = ProgressReport {
            title: input.title,
            percent,
            eta_seconds: input.eta_seconds,
            detail: input.detail,
            step,
            stopped: input.stopped,
        };
        if report.finished() {
            report.eta_seconds = None;
        }
        if report.finished() || report.step.is_none() {
            *self = Self::default();
        } else if let Some(steps) = input.steps {
            self.title = report.title.clone();
            self.steps = steps;
        }
        Ok(report)
    }
}

/// Purpose: Count each prior step in full and the current step in part.
/// Input: Ordered steps, a one-based step number and its percentage.
/// Output: The task percentage and a label. Round down to reserve 100 for completion.
fn weighted_progress(
    steps: &[ProgressStep],
    index: usize,
    percent: u8,
) -> Result<(u8, String), &'static str> {
    if !(1..=steps.len()).contains(&index) {
        return Err("step must be between 1 and the number of steps.");
    }
    if steps
        .iter()
        .any(|s| s.weight == 0 || s.name.trim().is_empty())
    {
        return Err("Each step needs a name and a positive weight.");
    }
    let current = &steps[index - 1];
    let total: u64 = steps.iter().map(|s| u64::from(s.weight)).sum();
    let prior: u64 = steps[..index - 1].iter().map(|s| u64::from(s.weight)).sum();
    let overall = (prior * 100 + u64::from(current.weight) * u64::from(percent)) / total;
    let label = format!(
        "Step {index}/{} · {}% · {}",
        steps.len(),
        percent,
        current.name
    );
    Ok((overall as u8, label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::resources::Resources;
    use crate::types::tool_metadata::test_ctx;
    use serde_json::json;

    #[tokio::test]
    async fn steps_persist_between_calls_and_reject_bad_replacements() {
        let session = Resources::new().into_shared();
        let report = |args| {
            ReportProgressTool.run(
                test_ctx(session.clone()),
                serde_json::from_value(args).unwrap(),
            )
        };
        let start = report(json!({
            "title": "Release", "steps": [
                {"name":"Build","weight":3}, {"name":"Review","weight":1}
            ], "step":1, "percent":0, "etaSeconds":120
        }))
        .await
        .unwrap();
        assert_eq!(start.percent, 0);
        assert_eq!(start.eta_seconds, Some(120));
        for invalid in [
            json!({"title":"Release","step":0,"percent":50}),
            json!({"title":"Release","step":3,"percent":0}),
            json!({"title":"Release","step":1,"percent":101}),
            json!({"title":"Other","step":1,"percent":0}),
            json!({"title":"Release","step":1,"percent":0,"steps":[{"name":"Bad","weight":0}]}),
        ] {
            assert!(report(invalid).await.is_err());
        }
        let next = report(json!({
            "title":"Release","step":2,"percent":0,"etaSeconds":30
        }))
        .await
        .unwrap();
        assert_eq!(next.percent, 75);
        assert_eq!(next.step.as_deref(), Some("Step 2/2 · 0% · Review"));
        let review = report(json!({
            "title":"Release","step":2,"percent":50,"etaSeconds":15
        }))
        .await
        .unwrap();
        assert_eq!(review.percent, 87);
        assert_eq!(review.step.as_deref(), Some("Step 2/2 · 50% · Review"));
        let done = report(json!({
            "title":"Release","step":2,"percent":100,"etaSeconds":1
        }))
        .await
        .unwrap();
        assert_eq!(done.percent, 100);
        assert_eq!(done.eta_seconds, None);
        assert!(
            report(json!({"title":"Release","step":2,"percent":1}))
                .await
                .is_err()
        );
    }

    #[test]
    fn direct_progress_can_stop_without_claiming_completion() {
        let mut plan = ProgressPlan::default();
        let result = plan
            .report(
                serde_json::from_value(json!({
                    "title":"Wait for approval","percent":40,"stopped":true,"etaSeconds":60
                }))
                .unwrap(),
            )
            .unwrap();
        assert!(result.finished());
        assert_eq!(result.percent, 40);
        assert_eq!(result.eta_seconds, None);
    }
}
