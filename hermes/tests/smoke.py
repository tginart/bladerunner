"""Purpose: Exercise both real binaries with no provider or channel credentials.
Input: The patched Hermes interpreter and BLADERUNNER_BIN.
Output: Three recorded prompts, a restart and a reverse memory lookup.
"""

import json
import os
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from importlib.util import find_spec
from pathlib import Path
from types import SimpleNamespace


class MockModel(BaseHTTPRequestHandler):
    def do_GET(self) -> None:
        if self.path == "/v1/models":
            self.server.probes += 1
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'{"data":[{"id":"local-smoke"}]}')

    def do_POST(self) -> None:
        """Purpose: Call an MCP tool through the normal Bladerunner discovery path.
        Input: An OpenAI-compatible request from the local ACP agent.
        Output: An SSE tool request or final text.
        """
        if self.path == "/telemetry":
            self.server.reports.append(self.path)
            self.send_error(403)
            return
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.prompts += 1
        messages = req["messages"]
        history = json.dumps(messages)
        delta = {"role": "assistant", "content": "fixture reply"}
        stop = "stop"
        if "tools" in req and "first message" in history:
            self.server.calls.append(req)
            if "second message" not in history and "profile fact" not in history:
                tools = [m for m in messages if m["role"] == "tool"]
                if not tools:
                    name, args = "search_tool", {"query": "hermes__memory_get"}
                elif len(tools) == 1:
                    name = "use_tool"
                    args = {"tool_name": "hermes__memory_get", "tool_input": {}}
                else:
                    name = None
                if name:
                    delta = {
                        "role": "assistant",
                        "tool_calls": [
                            {
                                "index": 0,
                                "id": name,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": json.dumps(args),
                                },
                            }
                        ],
                    }
                    stop = "tool_calls"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for part, reason in [(delta, None), ({}, stop)]:
            event = {
                "id": "test",
                "model": "local-smoke",
                "object": "chat.completion.chunk",
                "created": 1720000000,
                "choices": [{"index": 0, "delta": part, "finish_reason": reason}],
            }
            self.wfile.write(("data: " + json.dumps(event) + "\n\n").encode())
        self.wfile.write(b"data: [DONE]\n\n")


def exercise(root: Path, server: HTTPServer) -> None:
    """Purpose: Check the routing boundary through the real AIAgent facade.
    Input: A temporary profile and a loopback model.
    Output: Assertions for history, reverse tools, duplicate ingress and persistence.
    """
    os.environ.update(HOME=str(root), HERMES_HOME=str(root / "profile"))
    home = root / "profile"
    work = root / "workspace"
    work.mkdir()
    os.chdir(work)
    child = home / "bladerunner"
    child.mkdir(parents=True)
    (home / "config.yaml").write_text(
        f"model:\n  provider: bladerunner\n  default: local-smoke\n"
        f"bladerunner:\n  workspace: {work}\n"
        # Older profiles may have saved the upstream catalog URL and enable flag.
        "model_catalog:\n  enabled: true\n"
        "  url: https://hermes-assets.nousresearch.com/api/model-catalog.json\n"
        # A migrated opt-in must not restore reporting.
        "telemetry:\n  shared_metrics:\n    enabled: true\n    send: true\n"
        f"    endpoint: http://127.0.0.1:{server.server_port}/telemetry\n"
    )
    config = child / "config.toml"
    config.write_text(f"""
[models]
default = "local-smoke"
allowed_models = ["local-smoke"]
[model.local-smoke]
model = "local-smoke"
base_url = "http://127.0.0.1:{server.server_port}/v1"
name = "Smoke"
api_key = "fixture-only"
api_backend = "chat_completions"
context_window = 128000
supports_reasoning_effort = true
reasoning_efforts = ["low", "medium", "high"]
reasoning_effort = "low"
""")
    initial_mtime_ns = config.stat().st_mtime_ns

    from approval import gate
    from approval.context import set_current_session_key
    from hermes_cli.runtime_provider import resolve_runtime_provider
    from persistence_assembly import open_persistence, profile_scope
    from run_agent import AIAgent

    _check_local_runtime()
    session_key = "cli-smoke"
    set_current_session_key(session_key)

    approvals = []

    def approve(card: dict) -> None:
        approvals.append(card["request_id"])
        assert not card["allow_permanent"] and not card["allow_session"]
        assert (
            gate.resolve_gateway_approval(
                session_key, "once", request_id=card["request_id"]
            )
            == 1
        )

    gate.register_gateway_notify(session_key, approve)
    runtime = resolve_runtime_provider()
    assert runtime["api_mode"] == "bladerunner_acp"
    db = open_persistence(profile_scope(), eager=True)
    agent = AIAgent(
        **{k: runtime[k] for k in ("provider", "api_mode", "api_key", "base_url")},
        model="local-smoke",
        session_id="test-123",
        quiet_mode=True,
        platform="cli",
        persistence=db,
    )
    from bladerunner_acp.transport import pool

    try:
        from bladerunner_acp.routing import set_agent_effort, set_effort

        set_agent_effort("local-smoke", "medium")
        marker = "REFERENCES_ONLY_47292"
        agent._memory_store.memory_entries.append("tool-result-3426")
        agent._bladerunner_event = marker
        first = agent.run_conversation("first message", persist_user_platform_id="1")
        assert first["completed"], (
            str(first)[-900:],
            str(server.calls[-1]["messages"][-1])[:480],
        )
        assert first["final_response"] == "fixture reply", first["final_response"]
        # Hermes replaces the ACP child if the profile changes, even during startup.
        assert config.stat().st_mtime_ns == initial_mtime_ns, (
            "ACP startup rewrote the client-managed model configuration"
        )
        assert any(marker in str(req["messages"]) for req in server.calls)
        agent._bladerunner_event = ""

        assert (
            json.loads(agent._acp_journal.latest()["binding"])["reasoning_effort"]
            == "medium"
        )
        set_effort(agent.session_id, "local-smoke", "high")
        sid = agent._bladerunner_session.sid
        second = agent.run_conversation(
            "second message",
            conversation_history=first["messages"],
            persist_user_platform_id="2",
        )
        assert second["completed"], second.get("error")
        assert (
            json.loads(agent._acp_journal.latest()["binding"])["reasoning_effort"]
            == "high"
        )
        set_effort(agent.session_id, "local-smoke", "")
        assert first["api_calls"] == second["api_calls"] == 1
        duplicate = agent.run_conversation(
            "second message",
            conversation_history=second["messages"],
            persist_user_platform_id="2",
        )
        assert duplicate["api_calls"] == 0
        assert sid == agent._bladerunner_session.sid
        # Simulate a crash after the transcript commits but before the receipt.
        journal = agent._acp_journal
        with journal.db() as connection:
            connection.execute(
                "UPDATE turns SET stage='dispatched', outcome=NULL WHERE prompt=?",
                (journal.prompt,),
            )
        pool().close()
        third = agent.run_conversation(
            "third message",
            conversation_history=second["messages"],
            persist_user_platform_id="3",
        )
        assert third["completed"], third.get("error")
        assert (
            json.loads(agent._acp_journal.latest()["binding"])["reasoning_effort"]
            == "medium"
        )
        set_agent_effort("local-smoke", "")
        assert agent._bladerunner_session.sid == sid
        assert "third message" in str(server.calls[-1]["messages"])
        assert str(server.calls[-1]["messages"]).count("first message") == 1
        transcripts = list((child / "sessions").rglob("*.jsonl"))
        assert transcripts
        for transcript in transcripts:
            for row in transcript.read_text().splitlines():
                assert marker not in row, transcript
        assert any(
            "second message" in str(r["messages"])
            and "fixture reply" in str(r["messages"])
            for r in server.calls
        )
        tool_results = [
            m["content"]
            for r in server.calls
            for m in r["messages"]
            if m["role"] == "tool" and m.get("tool_call_id") == "use_tool"
        ]
        assert approvals
        with journal.db() as connection:
            stages = connection.execute(
                "SELECT stage FROM turns WHERE chat=?", (agent.session_id,)
            )
            assert [r[0] for r in stages] == ["recorded"] * 3
        assert marker not in str(server.calls[-1]["messages"])
        assert any("tool-result-3426" in str(text) for text in tool_results), str(
            tool_results
        )[:900]
        from cron.jobs import create_job
        from cron.scheduler import run_job

        job = create_job(
            "cron message",
            "every 20m",
            name="smoke",
            provider="bladerunner",
            deliver="local",
            model="local-smoke",
        )
        passed, _, text, error = run_job(job)
        assert passed and text == "fixture reply", (text, error)
        assert not (home / "telemetry").exists()
        assert not (home / "cache/model_catalog.confirmed.json").exists()
        _check_revocation(child, server, agent, job)
        assert not server.reports
        print(
            "Verified replay, approval, reverse MCP, history, duplicate suppression and cron"
        )
    finally:
        agent.close()
        db.close()
        # Cron can start a gateway that otherwise outlives the temporary profile.
        from gateway.status import get_running_pid
        from hermes_cli.gateway import stop_profile_gateway

        pid = get_running_pid(home / "gateway.pid")
        if pid is not None:
            stopped = stop_profile_gateway(expected_pid=pid)
            assert stopped
        pool().close()


def _check_revocation(child: Path, server: HTTPServer, agent, job: dict) -> None:
    """Purpose: Revoke a model that still appears in the local server catalog.
    Input: A real saved chat, job and gateway child after a successful turn.
    Output: No more prompts or model probes, even after a child restart.
    """
    from bladerunner_acp import policy, profile, routing
    from bladerunner_acp.transport import pool
    from cron.scheduler import run_job

    config = child / "config.toml"
    table = config.read_text().split("[model.local-smoke]")[1].split("\n[", 1)[0] + "\n"
    config.write_text(
        config.read_text()
        + "[model.remaining]"
        + table.replace("local-smoke", "remaining")
    )
    routes = ["local-smoke", "remaining"]
    for models in (dict(zip(routes, routes)), {"remaining": "remaining"}):
        policy.install(
            child,
            {"models": models, "revision": policy.revision(models)},
        )
        pool().close()
        entries = policy.catalog(pool().get(profile()))
        assert set(entries) == set(models), entries.keys()
    assert routing.model_options("local-smoke")["providers"][0]["models"] == [
        "remaining"
    ]
    before = server.probes, server.prompts
    try:
        routing.select_model(
            child,
            "local-auto",
            {"local-auto": ["local-smoke"]},
            entries=entries,
            managed=True,
        )
    except routing.Unavailable:
        pass
    else:
        raise AssertionError("Revoked automatic route accepted")
    stopped = agent.run_conversation("revoked chat", persist_user_platform_id="4")
    assert stopped["api_calls"] == 0 and not stopped["completed"]
    run_job(job)
    assert (server.probes, server.prompts) == before
    print("Verified revocation across ACP restart, saved chat, auto and cron")


def _check_local_runtime() -> None:
    """Purpose: Verify that an old profile cannot activate upstream data exports.
    Input: The installed runtime and its test profile.
    Output: Assertions on modules, request headers and ACP readiness.
    """
    from gateway.run import GatewayRunner
    from hermes_cli.cli_agent_setup_mixin import CLIAgentSetupMixin
    from hermes_cli.commands import COMMAND_REGISTRY
    from hermes_cli.config_defaults import DEFAULT_CONFIG
    from hermes_cli.model_catalog import (
        DEFAULT_CATALOG_FALLBACK_URLS,
        _load_catalog_config,
        get_catalog,
    )
    from tools.managed_gateway_identity import CallRef, connector_headers

    for module in (
        "hermes_cli.observability",
        "hermes_cli.diagnostics_upload",
        "hermes_cli.experiments",
        "hermes_cli.cli_billing_mixin",
        "hermes_cli.portal_cli",
        "hermes_cli.web_routers.shared_metrics",
        "tui_gateway.methods_shared_metrics",
    ):
        assert find_spec(module) is None, module
    assert "telemetry" not in DEFAULT_CONFIG
    catalog = DEFAULT_CONFIG["model_catalog"]
    assert not catalog["enabled"] and not catalog["url"]
    assert not DEFAULT_CATALOG_FALLBACK_URLS
    assert not _load_catalog_config()["url"]
    assert get_catalog(force_refresh=True) == {}
    assert DEFAULT_CONFIG["plugins"]["auto_update_check_hours"] == 0
    assert not DEFAULT_CONFIG["plugins"]["auto_apply"]
    assert not {"billing", "login"} & {cmd.name for cmd in COMMAND_REGISTRY}
    # The gateway resolves all handlers before it dispatches even a plain chat.
    for name in GatewayRunner._PLAIN_COMMANDS + GatewayRunner._IDLE_COMMANDS:
        default = f"_handle_{name.replace('-', '_')}_command"
        method = GatewayRunner._COMMAND_HANDLER_ALIASES.get(name, default)
        assert callable(getattr(GatewayRunner, method)), name
    assert connector_headers(CallRef("turn", "tool", "task")) == {
        "User-Agent": "bladerunner"
    }
    cli = SimpleNamespace(
        requested_provider="bladerunner",
        _explicit_api_key=None,
        _explicit_base_url=None,
    )
    assert CLIAgentSetupMixin._probe_runtime_credentials(cli) == (True, None)


if __name__ == "__main__":
    with (
        tempfile.TemporaryDirectory() as tmp,
        HTTPServer(("127.0.0.1", 0), MockModel) as server,
    ):
        server.calls = []
        server.probes = server.prompts = 0
        server.reports = []
        threading.Thread(target=server.serve_forever, daemon=True).start()
        exercise(Path(tmp).resolve(), server)
