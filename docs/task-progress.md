# Intelligent progress bars

In a fullscreen session, try this request.

> Plan the migration, run both scripts, and have two agents check the result.
> Include a progress bar in the plan. Estimate the duration of each phase
> and revise the ETA as results arrive.

The agent can use one bar for the whole job. Click the top-right bar or type
`/progress` to see the current step and detail. Drag the title bar or use the
arrow keys to move the window. Esc minimizes it. Press `x` to hide the bar
for this job. Neither action interrupts the work. You can reopen the latest
report with `/progress` even after the final result disappears.

## When the agent offers a bar

Choose **Intelligent progress bars** under **Agent & Approval** in `/settings`. The default
is **Auto**. In the config file, the equivalent key is
`[ui].intelligent_progress_bars`.

| Mode | Config value | What the harness tells the agent |
| --- | --- | --- |
| Auto | `auto` | Use a bar when asked or for a long job with measurable milestones. Skip quick tasks, open-ended work, and duplicate indicators. |
| On request | `on_request` | Use a bar only when the user asks for one for this task. |
| Off | `off` | Hide the bar immediately and omit the tool from subsequent prompts. |

Auto and On request are instructions to the model. The agent decides when to
report. Existing progress indicators work independently in all three modes.

## How the harness prompts the agent

The harness puts the selected instruction first in the `report_progress` tool
description. This keeps the instruction with the capability, including when a
user requests a bar during planning. The agent estimates weights in the plan
and starts the bar when execution begins.

Two other approaches may be useful if agents miss milestones. A reminder at
plan approval can carry estimates into execution, but misses jobs that skip
planning. A reminder after every tool call also covers ad hoc jobs, but can
prompt redundant updates during short operations.

## Reports and estimates

Each `report_progress` call sets a percentage. Use the same short title for
the duration of the job. For example, a single-phase job can send
`{"title":"Build","percent":40,"etaSeconds":90}`.

For a plan, send the ordered steps once. Weights indicate relative effort.

```json
{
  "title": "Migration",
  "steps": [
    {"name": "Export", "weight": 2},
    {"name": "Import", "weight": 6},
    {"name": "Review", "weight": 2}
  ],
  "step": 1,
  "percent": 0,
  "etaSeconds": 600
}
```

When the export succeeds, start the import at zero. The harness already counts
the export, so the bar shows 20% overall.

```json
{"title":"Migration","step":2,"percent":0,"etaSeconds":480,"detail":"Export complete"}
```

When the import reaches halfway, send the next report.

```json
{"title":"Migration","step":2,"percent":50,"etaSeconds":310,"detail":"5 of 10 batches"}
```

The bar shows **50%** overall. The export accounts for 20% and half the
import accounts for another 30%. Step numbers start at 1. Each previous
step counts as complete. For parallel checks, use a single step and report
the fraction of checks that finished.

The agent reports milestones it observes from scripts, subagents, or external
events. The terminal does not parse script output. The ETA refers to the whole
job and can change with each report. Omit it when unknown. If the estimate
expires, the percentage stays fixed until the next report. Send 100% on the
last step after verification, or set `stopped` to true if work ends early.

## When the ETA looks wrong

The harness measures wall time between reports, including model calls and
verification. At a new milestone, it compares the agent's ETA with the time
remaining at the observed pace. For example, if the first 30% took 21 seconds,
the next 70% would take about 49 seconds at that pace. An estimate of 28
seconds would trigger a reminder.

The harness sends a private reminder when the difference is at least 10 seconds
and more than 25% of the reported ETA, or when the ETA expires. It adds the
reminder to the next normal model request. A long command can therefore run
past its ETA before the agent receives the reminder. The harness sends at most
one reminder per estimate and at most one per minute for the current job.
The agent can revise or clear the ETA. Only a new report can advance the bar.
