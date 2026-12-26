"""Purpose: Check the installed browser, delegation and model boundaries.
Input: A packaged runtime and disposable endpoints with no public traffic.
Output: Tests for the model picker, local fallback and per-task approval.
"""

import json
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import bladerunner_acp
from bladerunner_acp import peers, routing, services
from bladerunner_acp.journal import Journal


class Catalog(BaseHTTPRequestHandler):
    def do_GET(self) -> None:
        if (
            self.path != "/v1/models"
            or self.headers.get("Authorization") != "Bearer fixture"
        ):
            self.send_error(401)
            return
        self.send_response(200)
        self.end_headers()
        models = [{"id": model} for model in self.server.models]
        self.wfile.write(json.dumps({"data": models}).encode())


class HomebaseTests(unittest.TestCase):
    def test_switch_between_turns(self) -> None:
        """Purpose: Verify priority, hot model changes, and explicit cloud choice.
        Input: Two configured model IDs with variable availability.
        Output: Selection by exact ID with no fallback on a direct choice.
        """
        with (
            tempfile.TemporaryDirectory() as folder,
            HTTPServer(("127.0.0.1", 0), Catalog) as server,
        ):
            root = Path(folder)
            (root / "key").write_text("fixture\n")
            config = (
                f'[auth_provider.studio]\ncommand="/bin/cat"\nargs=["{root}/key"]\n'
            )
            for name in ["studio", "spark"]:
                config += f"""
[model.{name}]
model="{name}-model"
auth_provider="studio"
base_url="http://127.0.0.1:{server.server_port}/v1"
"""
            (root / "config.toml").write_text(config)
            pools = {
                "local-auto": ["spark", "studio"],
                "mixed": ["spark", "studio", "openai-codex/test"],
            }
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                for available, expected in [
                    (["studio-model"], "studio"),
                    (["spark-model", "studio-model"], "spark"),
                    (["spark-model"], "spark"),
                ]:
                    server.models = available
                    self.assertEqual(
                        routing.select_model(root, "local-auto", pools), expected
                    )
                server.models = ["wrong-model"]
                with self.assertRaises(routing.Unavailable):
                    routing.select_model(root, "local-auto", pools)
                self.assertEqual(
                    routing.select_model(root, "mixed", pools), "openai-codex/test"
                )
                self.assertEqual(routing.select_model(root, "spark", pools), "spark")
            finally:
                server.shutdown()
                thread.join()

    def test_private_destinations(self) -> None:
        for url in (
            "https://example.com",
            "http://100.63.1.2",
            "https://abc@100.80.0.2",
            "file:///tmp",
        ):
            with self.assertRaises(ValueError):
                routing.private_endpoint(url)
        for url in (
            "http://127.0.0.1",
            "http://100.64.0.12:9900",
            "http://[fd7a:115c:a1e0::1]",
        ):
            self.assertTrue(routing.private_endpoint(url))
        with self.assertRaises(ValueError):
            peers.peer_names({"peers": {"../another": {}}})

    def test_approved_worker(self) -> None:
        """Purpose: Reuse only the same action's one-time ACP approval.
        Input: Permission and MCP requests from a single Chief turn.
        Output: One handoff. Duplicate calls read its receipt. Nested calls fail.
        """
        with tempfile.TemporaryDirectory() as folder:
            cfg = SimpleNamespace(
                home=Path(folder), workspace=folder, peers=("studio",), delegates=()
            )
            agent = SimpleNamespace(platform="cli", valid_tool_names=["delegate_task"])
            turn = SimpleNamespace(
                cfg=cfg,
                agent=agent,
                active=True,
                cancelled=threading.Event(),
                approved_handoffs=set(),
                journal=Journal(cfg.home, "a2a-test"),
            )
            task = {"agent": "studio", "message": "Calculate 1 + 1."}
            request = {
                "id": 1,
                "method": "tools/call",
                "params": {"name": "a2a_call", "arguments": task},
            }
            permission = {
                "options": [{"kind": "allow_once", "optionId": "yes"}],
                "toolCall": {
                    "rawInput": {
                        "variant": "UseTool",
                        "tool_name": "hermes__a2a_call",
                        "tool_input": task,
                    }
                },
            }
            with (
                patch.object(services, "ask", side_effect=[True, False]) as ask,
                patch.object(peers, "call_worker", return_value="2") as call,
            ):
                self.assertIn("a2a_call", services.enabled(turn))
                services.decide(turn, permission)
                receipt = services.mcp(turn, request)
                self.assertIn("result", receipt)
                self.assertEqual(receipt, services.mcp(turn, request))
                ask.assert_called_once()
                call.assert_called_once_with(cfg.home, **task)
                self.assertFalse(turn.approved_handoffs)
                self.assertEqual(
                    services.execute(turn, "a2a_call", dict(task, message="changed")),
                    "Approval denied",
                )
                self.assertEqual(
                    services.execute(
                        turn, "a2a_call", dict(task, agent="http://127.0.0.1")
                    ),
                    "Worker denied",
                )
                for agent.platform in ("cron", "a2a"):
                    self.assertNotIn("a2a_call", services.enabled(turn))
                agent.platform = "cli"
                agent.valid_tool_names = []
                self.assertNotIn("a2a_call", services.enabled(turn))

    def test_picker_and_switch(self) -> None:
        from hermes_cli.inventory import (
            build_model_options_payload,
            load_picker_context,
        )
        from hermes_cli.model_switch import switch_model

        cfg = {
            "model": {"provider": "bladerunner", "default": "local-auto"},
            "bladerunner": {
                "models": ["openai-codex/test"],
                "model_pools": {"local-auto": ["mac"]},
            },
        }
        with patch("hermes_cli.config.load_config", return_value=cfg):
            options = build_model_options_payload(load_picker_context(config=cfg))
            self.assertEqual(
                options["providers"][0]["models"], ["local-auto", "openai-codex/test"]
            )
            choice = switch_model(
                raw_input="openai-codex/test",
                current_provider="bladerunner",
                current_model="local-auto",
            )
            self.assertEqual(choice.api_mode, "bladerunner_acp")
            self.assertEqual(choice.target_provider, "bladerunner")

    def test_local_webapp(self) -> None:
        from hermes_cli.dashboard_auth import login_page
        from hermes_cli.webapp_page_policy import page_headers

        dist = Path(bladerunner_acp.__file__).resolve().parents[1] / "browser-ui"
        self.assertTrue((dist / "index.html").is_file())
        html = login_page._LOGIN_HTML_TEMPLATE
        self.assertNotIn("https://", html)
        self.assertNotIn("nous", html.lower())
        request = SimpleNamespace(
            app=SimpleNamespace(state=SimpleNamespace(ui_surface="webapp"))
        )
        headers = page_headers(request, "<html></html>", {})
        policy = headers["Content-Security-Policy"]
        self.assertIn("connect-src 'self' data: blob:", policy)
        self.assertNotIn("https:", policy)
