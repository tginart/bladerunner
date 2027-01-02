"""Purpose: Bind reverse ACP requests to the active Hermes agent.
Input: A single turn, its offered options and MCP messages.
Output: A one-time permission decision or an MCP response.
"""

import json
import threading
from typing import Any

# The model cannot pass a different store, job script, program or toolset.
TOOLS = {
    "memory_get": ("memory", (), "Read the profile memory."),
    "memory_search": ("memory", ("query",), "Find a profile memory."),
    "memory_save": ("memory", ("content",), "Add a durable profile fact."),
    "skills_list": ("skills_list", (), "List enabled skills."),
    "skill_view": ("skill_view", ("name",), "Read one enabled skill."),
    "session_search": ("session_search", ("query",), "Search past sessions."),
    "cron_list": ("cronjob", (), "List scheduled work."),
    "cron_create": ("cronjob", ("schedule", "prompt"), "Schedule an agent prompt."),
    "send_message": ("send_message", ("target", "message"), "Send an extra message."),
    "a2a_call": (
        "delegate_task",
        ("agent", "message"),
        "Send a task to one named Bladerunner worker and wait for its reply.",
    ),
    "delegate_task": (
        "delegate_task",
        ("target", "task"),
        "Queue a task for a profile.",
    ),
}
WRITES = {"a2a_call", "memory_save", "cron_create", "send_message", "delegate_task"}


def decide(turn: Any, params: dict) -> dict:
    """Purpose: Limit consent to the specific option offered by the agent.
    Input: ACP permission options and a live Hermes approval route.
    Output: A selected option ID or cancellation on any missing authority.
    """
    options = {o["kind"]: o["optionId"] for o in params["options"]}
    denied = {"outcome": {"outcome": "cancelled"}}
    if "allow_once" not in options or turn.cancelled.is_set():
        return denied
    if turn.agent.platform == "a2a":
        return denied
    tool = params["toolCall"]
    raw = tool.get("rawInput")
    handoff = (
        isinstance(raw, dict)
        and raw.get("variant") == "UseTool"
        and raw.get("tool_name") == "hermes__a2a_call"
    )
    if handoff:
        allowed = _ask_handoff(turn, raw.get("tool_input"))
    else:
        text = json.dumps(raw or tool.get("content") or tool.get("title"))
        label = f"{turn.agent.platform} · {turn.cfg.workspace} · {tool.get('title', 'Tool')}"
        allowed = ask(turn, text, label)
    if turn.cancelled.is_set():
        return denied
    key = "allow_once" if allowed else "reject_once"
    if key not in options:
        return denied
    # Bladerunner can ask before the MCP call. Consume that exact approval
    # once in execute(). A different task still needs its own approval.
    if allowed and handoff:
        turn.approved_handoffs.add(json.dumps(raw["tool_input"], sort_keys=True))
    return {"outcome": {"outcome": "selected", "optionId": options[key]}}


def _ask_handoff(turn: Any, args: object) -> bool:
    """Purpose: Show the exact recipient and task at either approval point.
    Input: A proposed worker call. Output: Consent for this task only.
    """
    if not isinstance(args, dict) or set(args) != {"agent", "message"}:
        return False
    agent, message = args["agent"], args["message"]
    if (
        agent not in turn.cfg.peers
        or not isinstance(message, str)
        or not message.strip()
    ):
        return False
    return ask(turn, f"Send to {agent}\n\n{message}", "Bladerunner handoff")


def ask(turn: Any, text: str, label: str) -> bool:
    """Purpose: Use the originating gateway or interactive CLI.
    Input: The complete proposed action and workspace.
    Output: True only for explicit one-time consent before the deadline.
    """
    from agent.redact import redact_approval_display
    from approval import gate
    from approval.context import (
        _get_approval_timeout,
        _no_user_can_answer,
        get_current_session_key,
    )
    from tools.terminal_tool import _get_approval_callback

    if len(text) > 8000 or turn.cancelled.is_set():
        return False
    text = redact_approval_display(text)
    label = redact_approval_display(label)
    key = get_current_session_key(default="")
    notify = gate._gateway_notify_cb(key) if key else None
    if notify:
        from datetime import datetime, timedelta, timezone

        seconds = min(turn.cfg.approval_timeout_s, _get_approval_timeout())
        if seconds <= 0:
            return False
        deadline = datetime.now(timezone.utc) + timedelta(seconds=seconds)
        label += f" · expires {deadline:%H:%M:%S} UTC"
        data = gate._gateway_command_prompt(
            text,
            label,
            "bladerunner",
            [],
            one_shot=True,
            allow_permanent=False,
            runs_on=None,
            smart_denied=False,
        )

        def publish(payload: dict) -> None:
            request = payload["request_id"]
            turn.cards.add((key, request))
            if turn.cancelled.is_set():
                gate.withdraw_gateway_approval(key, request, "interrupted")
                return
            notify(payload)

        timer = threading.Timer(seconds, turn.withdraw)
        timer.start()
        try:
            answer = gate._await_gateway_decision(key, publish, data, coalesce=False)
            return bool(answer.get("resolved") and answer.get("choice") == "once")
        finally:
            timer.cancel()
    if turn.agent.platform not in ("cli", "tui") or _no_user_can_answer():
        return False
    callback = _get_approval_callback()
    if not callback:
        return False
    return (
        gate.canonical_approval_choice(callback(text, label, allow_permanent=False))
        == "once"
    )


def enabled(turn: Any) -> dict:
    if turn.agent.platform == "a2a":
        return {}
    names = set(turn.agent.valid_tool_names)
    out = {}
    for name, (native, fields, description) in TOOLS.items():
        if native not in names:
            continue
        if native == "memory" and not getattr(turn.agent, "_memory_store", None):
            continue
        if name == "a2a_call" and (
            not turn.cfg.peers or turn.agent.platform in ("cron", "a2a")
        ):
            continue
        if name == "delegate_task" and (
            not turn.cfg.delegates or turn.agent.platform in ("cron", "a2a")
        ):
            continue
        if name == "send_message" and not turn.cfg.destinations:
            continue
        out[name] = {
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object",
                "additionalProperties": False,
                "properties": {k: {"type": "string"} for k in fields},
                "required": list(fields),
            },
        }
    if "a2a_call" in out:
        out["a2a_call"]["inputSchema"]["properties"]["agent"]["enum"] = list(
            turn.cfg.peers
        )
    return out


def mcp(turn: Any, message: dict) -> dict:
    """Purpose: Preserve the inner MCP ID and enforce the current tool grant.
    Input: The registered server's request.
    Output: A public MCP result or a bounded error with no exception details.
    """
    response = {"jsonrpc": "2.0", "id": message["id"]}
    method = message["method"]
    params = message.get("params", {})
    if method == "initialize":
        result = {
            "protocolVersion": params["protocolVersion"],
            "serverInfo": {"name": "hermes", "version": "1"},
            "capabilities": {"tools": {}},
        }
    elif method == "ping":
        result = {}
    elif method == "tools/list":
        result = {"tools": list(enabled(turn).values())}
        turn.discovered.set()
    elif method == "tools/call":
        name = params["name"]
        args = params.get("arguments", {})
        if (
            not turn.active
            or turn.cancelled.is_set()
            or name not in enabled(turn)
            or set(args) != set(TOOLS[name][1])
            or not all(isinstance(v, str) and 0 < len(v) <= 8192 for v in args.values())
        ):
            return {
                **response,
                "error": {"code": -32602, "message": "Unauthorized tool or arguments"},
            }

        def invoke() -> str:
            return execute(turn, name, args)

        if name in WRITES:
            text = turn.journal.effect(name, args, invoke)
        else:
            text = invoke()
        result = {"content": [{"type": "text", "text": text[:32768]}]}
    else:
        return {**response, "error": {"code": -32601, "message": "Method unavailable"}}
    return {**response, "result": result}


def execute(turn: Any, name: str, args: dict) -> str:
    """Purpose: Execute a validated operation through its owning profile.
    Input: Only the named arguments in TOOLS.
    Output: A bounded tool result or a safe receipt.
    """
    from tools.calls import handle_function_call

    agent = turn.agent
    if name.startswith("memory_"):
        store = agent._memory_store
        if not store.memory_enabled:
            return "Memory disabled"
        if name == "memory_save":
            from tools.memory_tool import memory_tool

            result = memory_tool(action="add", content=args["content"], store=store)
            return (
                "Memory saved"
                if json.loads(result).get("success")
                else "Memory rejected"
            )
        query = args.get("query", "").casefold()
        return json.dumps([m for m in store.memory_entries if query in m.casefold()])
    if name == "cron_list":
        from cron.jobs import list_jobs

        return json.dumps(
            [{k: j.get(k) for k in ("id", "name", "schedule")} for j in list_jobs()]
        )
    if name in {"cron_create", "send_message", "delegate_task", "a2a_call"}:
        if name == "a2a_call" and args["agent"] not in turn.cfg.peers:
            return "Worker denied"
        if name == "send_message" and args["target"] not in turn.cfg.destinations:
            return "Destination denied"
        if name == "a2a_call":
            request = json.dumps(args, sort_keys=True)
            if request in turn.approved_handoffs:
                turn.approved_handoffs.remove(request)
                approved = True
            else:
                approved = _ask_handoff(turn, args)
        else:
            approved = ask(turn, json.dumps(args), name)
        if not approved or not turn.active or turn.cancelled.is_set():
            return "Approval denied"
        if name == "a2a_call":
            from .peers import call_worker

            try:
                return call_worker(turn.cfg.home, **args)
            except OSError:
                return (
                    f"Unknown outcome from {args['agent']}. Do not retry. "
                    "Check the worker before another handoff."
                )
        if name == "cron_create":
            from cron.jobs import create_job

            job = create_job(**args, provider="bladerunner", deliver="local")
            return f"Created job {job['id']}"
        if name == "delegate_task":
            from .migration import delegate

            return delegate(turn.cfg, **args)
    result = handle_function_call(
        TOOLS[name][0],
        args,
        session_id=agent.session_id,
        task_id=turn.state.effective_task_id,
        turn_id=turn.state.turn_id,
        enabled_tools=list(agent.valid_tool_names),
        enabled_toolsets=agent.enabled_toolsets,
        disabled_toolsets=agent.disabled_toolsets,
    )
    if name == "send_message":
        return "Send failed" if json.loads(result).get("error") else "Sent"
    return result
