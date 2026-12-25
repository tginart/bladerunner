//! Purpose: Run a single JavaScript module in a fresh, bounded QuickJS context.
//! Input: A workflow source, JSON arguments and the shared workflow host.
//! Output: A workflow outcome with the same quota and replay rules as Rhai.

use std::cell::RefCell;
use std::rc::Rc;

use rquickjs::{CatchResultExt, Context, Ctx, Function, Module, Object, Promise, Runtime};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{Ctx as Host, outcome_from_error, run_parallel};
use crate::{AgentOpts, MAX_PARALLEL, MetaError, PhaseMeta, WorkflowMeta, WorkflowOutcome};

const HEAP_BYTES: usize = 64 * 1024 * 1024;
const STACK_BYTES: usize = 256 * 1024;
const HOST_SCRIPT: &str = include_str!("host.js");

pub(crate) fn has_header(script: &str) -> bool {
    header_lines(script).is_some_and(|mut lines| lines.next() == Some("---"))
}

/// Purpose: Read the front matter without evaluation of project code.
/// Input: A JavaScript module with a leading documentation comment.
/// Output: Metadata for the common name, phase and size checks.
pub(crate) fn parse_meta(script: &str) -> Result<WorkflowMeta, MetaError> {
    let mut lines = header_lines(script).ok_or(MetaError::MetaNotFirst)?;
    if lines.next() != Some("---") {
        return Err(MetaError::MetaNotFirst);
    }
    let mut name = None;
    let mut description = None;
    let mut when_to_use = None;
    let mut phases = Vec::new();
    for line in lines {
        if line == "---" {
            return Ok(WorkflowMeta {
                name: name.ok_or(MetaError::MissingField("name"))?,
                description: description.ok_or(MetaError::MissingField("description"))?,
                when_to_use,
                phases,
            });
        }
        let (key, value) = line.split_once(':').ok_or_else(|| {
            MetaError::Parse(format!("expected key and value in front matter: {line}"))
        })?;
        let value = value.trim();
        let field = match key.trim() {
            "name" => &mut name,
            "description" => &mut description,
            "when_to_use" => &mut when_to_use,
            "phase" => {
                let (title, detail) = value
                    .split_once(" -- ")
                    .map_or((value, None), |(t, d)| (t.trim(), Some(d.trim().into())));
                phases.push(PhaseMeta {
                    title: title.into(),
                    detail,
                });
                continue;
            }
            key => return Err(MetaError::Parse(format!("unknown front-matter key: {key}"))),
        };
        if field.replace(value.to_owned()).is_some() {
            return Err(MetaError::Parse(format!(
                "duplicate front-matter key: {key}"
            )));
        }
    }
    Err(MetaError::Parse(
        "missing closing --- in workflow header".into(),
    ))
}

pub(crate) fn compile(script: &str) -> Result<(), String> {
    let runtime = runtime().map_err(|e| e.to_string())?;
    let context = Context::full(&runtime).map_err(|e| e.to_string())?;
    context.with(|ctx| {
        Module::declare(ctx.clone(), "workflow.js", script.trim_start())
            .catch(&ctx)
            .map(|_| ())
            .map_err(|e| e.to_string())
    })
}

/// Purpose: Limit the interpreter without a time limit on child agents.
/// Input: The module, its arguments, the host, a cancel token and an operation limit.
/// Output: The script result or a terminal state from the engine or host.
pub(super) fn run(
    script: &str,
    args: Value,
    host: &Rc<RefCell<Host>>,
    cancel: CancellationToken,
    max_ops: u64,
) -> WorkflowOutcome {
    let result = (|| {
        let meta = parse_meta(script).map_err(failed)?;
        let rt = runtime().map_err(failed)?;
        let stop = cancel.clone();
        // QuickJS-NG polls the interrupt handler every 10,000 ticks.
        let mut polls = max_ops.div_ceil(10_000);
        rt.set_interrupt_handler(Some(Box::new(move || {
            if stop.is_cancelled() || polls == 0 {
                return true;
            }
            polls -= 1;
            false
        })));
        let context = Context::full(&rt).map_err(failed)?;
        context.with(|ctx| execute(ctx, script, args, &meta, host, &cancel))
    })();
    if cancel.is_cancelled() {
        return WorkflowOutcome::Cancelled;
    }
    match result {
        Ok(result) => WorkflowOutcome::Completed { result },
        Err(outcome) => outcome,
    }
}

fn header_lines(script: &str) -> Option<impl Iterator<Item = &str>> {
    let script = script.trim_start();
    let script = if script.starts_with("#!") {
        script.split_once('\n')?.1
    } else {
        script
    };
    let comment = script.trim_start().strip_prefix("/*")?.split_once("*/")?.0;
    Some(
        comment
            .lines()
            .map(|s| s.trim().trim_start_matches('*').trim())
            .filter(|s| !s.is_empty()),
    )
}

fn runtime() -> rquickjs::Result<Runtime> {
    let rt = Runtime::new()?;
    rt.set_memory_limit(HEAP_BYTES);
    rt.set_max_stack_size(STACK_BYTES);
    Ok(rt)
}

/// Purpose: Advance promises until the script returns or needs agent replies.
/// Input: A private JS context, the module, the metadata and the host.
/// Output: A JSON value or a terminal outcome.
/// Method:
/// 1. Load the module without a module loader or any operating system bindings.
/// 2. Run each group of outstanding requests through the journal in call order.
/// 3. Reject a stalled promise instead of a wait without a source of events.
fn execute(
    ctx: Ctx<'_>,
    script: &str,
    args: Value,
    meta: &WorkflowMeta,
    host: &Rc<RefCell<Host>>,
    cancel: &CancellationToken,
) -> Result<Value, WorkflowOutcome> {
    let bridge: Object = ctx.eval(HOST_SCRIPT).catch(&ctx).map_err(failed)?;
    let requests: Function = bridge.get("requests").map_err(failed)?;
    let settle: Function = bridge.get("settle").map_err(failed)?;
    let module = Module::declare(ctx.clone(), "workflow.js", script.trim_start())
        .catch(&ctx)
        .map_err(failed)?;
    let (module, ready) = module.eval().catch(&ctx).map_err(failed)?;
    ready.finish::<()>().catch(&ctx).map_err(failed)?;
    let main: Function = module
        .get("default")
        .map_err(|_| failed("expected export default async function(args)"))?;
    let input = ctx
        .json_parse(args.to_string())
        .catch(&ctx)
        .map_err(failed)?;
    let promise: Promise = main.call((input,)).catch(&ctx).map_err(failed)?;
    loop {
        if cancel.is_cancelled() {
            return Err(WorkflowOutcome::Cancelled);
        }
        let result = match promise.finish::<rquickjs::Value>() {
            Ok(value) => Some(value),
            Err(rquickjs::Error::WouldBlock) => None,
            Err(error) => return Err(failed(rquickjs::CaughtError::from_error(&ctx, error))),
        };
        let batch: String = requests.call(()).catch(&ctx).map_err(failed)?;
        if let Some(value) = result {
            if batch != "[]" {
                return Err(failed("workflow returned before it awaited its agents"));
            }
            let Some(json) = ctx.json_stringify(value).catch(&ctx).map_err(failed)? else {
                return Ok(Value::Null);
            };
            return serde_json::from_str(&json.to_string().map_err(failed)?).map_err(failed);
        }
        let replies = run_batch(host, meta, &batch)?;
        settle
            .call::<_, ()>((replies,))
            .catch(&ctx)
            .map_err(failed)?;
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    prompt: String,
    options: Options,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    label: Option<String>,
    model: Option<String>,
    schema: Option<Value>,
    #[serde(default)]
    readonly: bool,
}

/// Purpose: Pass only documented agent options across the interpreter boundary.
/// Input: A batch of serialized calls and the workflow definition.
/// Output: JSON replies in the order of the original calls.
fn run_batch(
    host: &Rc<RefCell<Host>>,
    meta: &WorkflowMeta,
    batch: &str,
) -> Result<String, WorkflowOutcome> {
    let requests: Vec<Request> = serde_json::from_str(batch).map_err(failed)?;
    if requests.is_empty() {
        return Err(failed("unresolved promise with no pending workflow agents"));
    }
    if requests.len() > MAX_PARALLEL {
        return Err(failed(format!(
            "at most {MAX_PARALLEL} simultaneous agents"
        )));
    }
    let mut agents = Vec::with_capacity(requests.len());
    for Request { prompt, options } in requests {
        if prompt.trim().is_empty() {
            return Err(failed("agent prompt must not be empty"));
        }
        let mut label = options.label;
        let mut phase = None;
        if let Some((title, name)) = label.as_deref().and_then(|s| s.split_once('/'))
            && meta.phases.iter().any(|p| p.title == title)
        {
            phase = Some(title.to_owned());
            label = Some(name.to_owned());
        }
        agents.push(AgentOpts {
            prompt,
            label,
            phase,
            model: options.model,
            capability_mode: options.readonly.then(|| "read-only".into()),
            output_schema: options.schema,
            ..Default::default()
        });
    }
    let structured = agents
        .iter()
        .map(|a| a.output_schema.is_some())
        .collect::<Vec<_>>();
    let results = run_parallel(host, agents).map_err(|e| outcome_from_error(*e))?;
    let replies: Vec<_> = results
        .iter()
        .zip(structured)
        .map(|(r, typed)| agent_reply(r, typed))
        .collect();
    serde_json::to_string(&replies).map_err(failed)
}

fn agent_reply(result: &Value, structured: bool) -> Value {
    let status = if result["cancelled"] == true {
        "cancelled"
    } else if result["success"] == true {
        "completed"
    } else {
        "failed"
    };
    let output = &result["output"];
    let text = match output {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        value => value.to_string(),
    };
    let mut reply = json!({ "status": status, "text": text });
    if structured && status == "completed" {
        reply["structured"] = output.clone();
    }
    reply
}

fn failed(error: impl std::fmt::Display) -> WorkflowOutcome {
    WorkflowOutcome::Failed {
        error: format!("JavaScript workflow: {error}"),
    }
}
