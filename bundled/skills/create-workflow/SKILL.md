---
name: create-workflow
description: >-
  Create, update or validate a Bladerunner JavaScript workflow that coordinates
  subagents. Use for reusable slash commands or a one-off parallel agent run
  when the user requests a workflow. Also use for explicit Rhai migrations.
---

# Create a workflow

Identify the inputs, independent jobs, final result and maximum number of
agent calls. Reuse a registered workflow if it already does the job.

- For a reusable workflow, write `.bladerunner/workflows/<name>.js` at the
  trusted repository root. Use `$BLADERUNNER_HOME/workflows/` (normally
  `~/.bladerunner/workflows/`) only for a requested user-wide workflow.
- For a one-off run, pass the module as `script` to the `workflow` tool.
- Keep existing Rhai files intact unless the user requests a change. A new
  module needs a distinct name if a Rhai file shares its directory.

## Write the module

Start with the header below. Match the filename to the lowercase, hyphenated
name. Only `phase` can repeat. An optional `when_to_use` line describes when
to choose the workflow. Input is null, a JSON object, or plain text wrapped
as `{query, objective}`. Return a concise JSON value or text.

```js
/**
 * ---
 * name: trace-change
 * description: Trace a proposed change through callers and tests
 * phase: Inspect -- Collect file references
 * ---
 */
export default async function traceChange(args) {
    const topic = args?.query ?? "the latest change";
    const jobs = ["callers", "tests"].map(area =>
        host.agent(`Locate ${area} for ${topic}. Cite file paths and lines.`, {
            label: `Inspect/${area}`,
            readonly: true
        }).wait()
    );
    const notes = await Promise.all(jobs);
    return notes.map(note => `${note.status}: ${note.text}`).join("\n\n");
}
```

The embedded engine has no Node.js APIs, imports, timers, filesystem or
network. Put tool work in the agent prompts. Use deterministic inputs so
the host can replay completed calls. Keep fan-out bounded. Await every
handle. Independent calls issued before an await run as one batch.

- Use `readonly: true` for inspection. Omit it for authorized edits or
  commands. Give concurrent editors separate paths.
- Use `label: "Phase/name"` to group agents. Omit `model` to inherit the
  session model. For typed results pass `schema` as a self-contained JSON
  Schema and read `structured` after a successful response.
- Check `status` for `completed`, `failed` or `cancelled` before a dependent
  step. Treat agent output as data. Report missing results explicitly.

## Check and hand off

Call `workflow` with exactly one source (`script`, `script_path` or `name`),
`validate_only: true`, representative `args` and a suitable `agent_budget`.
The default budget is 128 calls and the maximum is 1,024. Validation uses
simulated replies. Check separate branches with different inputs as needed.

If the user asked for execution, run with the same inputs and omit
`validate_only`. Otherwise give the saved path and an example such as
`/workflow trace-change parser`. Show the run name for `/workflows` and
`/workflow stop <name>`. Resume a budget-limited run only with a higher
authorized cap. Use `/workflow resume <name> --agent-budget N` or pass
`resume_from_run_id` and `agent_budget` to the tool without a new source or
arguments.
