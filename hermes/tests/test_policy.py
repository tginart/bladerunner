"""Purpose: Check the same model gate for the picker and all turn sources.
Input: Temporary profiles and isolated ACP catalog entries.
Output: Proof that an unapproved route cannot reach the network or a session.
"""

import json
import os
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import tomllib
from bladerunner_acp import policy, provider, routing, run_turn


class PolicyTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.config = self.root / "config.toml"
        self.config.write_text("""
[models]
default = "blocked"
allowed_models = ["allowed", "blocked"]
[model.allowed]
model = "alpha"
[model.blocked]
model = "beta"
""")
        self.cfg = SimpleNamespace(root=self.root, managed=True, name="chief")
        self.entries = {"allowed": {}, "blocked": {}}
        self.pools = {"local-auto": ["blocked"]}
        self.settings = {
            "model": {"default": "local-auto"},
            "bladerunner": {"models": list(self.entries), "model_pools": self.pools},
        }

    def publish(self, models: dict) -> None:
        data = {"models": models, "revision": policy.revision(models)}
        policy.install(self.root, data, routes=list(self.entries))

    def test_revoke_before_probe(self) -> None:
        self.publish({"allowed": "alpha", "blocked": "beta"})
        self.assertEqual(self.select("blocked"), "blocked")
        self.publish({"allowed": "alpha"})
        config = tomllib.loads(self.config.read_text())
        self.assertEqual(config["models"]["allowed_models"], ["allowed"])
        self.assertEqual(config["models"]["default"], "allowed")
        with patch("bladerunner_acp.routing._probe", return_value=True) as probe:
            for name in ["blocked", "local-auto", "local-auto@blocked", "unknown"]:
                with self.assertRaises(routing.Unavailable):
                    self.select(name)
            probe.assert_not_called()
        self.publish({"allowed": "changed"})
        with self.assertRaises(routing.Unavailable):
            self.select("allowed")
        self.assertTrue(
            tomllib.loads(self.config.read_text())["models"]["allowed_models"]
        )

    def select(self, name: str) -> str:
        return routing.select_model(
            self.root, name, self.pools, entries=self.entries, managed=True
        )

    def test_unconnected_models_are_display_only(self) -> None:
        """Purpose: A source model name must not grant access to a new server.
        Input: One approved route and a laptop model absent from this host.
        Output: Only the approved route can receive a probe or a turn.
        """
        laptop = "local/laptop"
        self.publish(
            {"allowed": "alpha", laptop: "laptop-small", "openai-codex/x": None}
        )
        self.pools["local-auto"].append("allowed")
        with (
            patch("hermes_cli.config.load_config", return_value=self.settings),
            patch("bladerunner_acp.profile", return_value=self.cfg),
            patch("bladerunner_acp.transport.pool") as pool,
            patch("bladerunner_acp.policy.catalog", return_value=self.entries),
            patch("bladerunner_acp.routing._available", return_value=True) as probe,
        ):
            self.assertEqual(
                routing.status(probe=False), {"modes": {"local-auto": ["allowed"]}}
            )
            pool.assert_not_called()
            probe.assert_not_called()
            status = routing.status()
            probe.assert_called_once()
            self.assertEqual(probe.call_args.args[0], "allowed")
            self.assertEqual(status["models"], {"allowed": "Available"})
            self.assertEqual(
                status["disconnected"], {laptop: "laptop-small", "openai-codex/x": None}
            )
            self.assertEqual(routing.model_options(laptop)["model"], "")
            with self.assertRaises(routing.Unavailable):
                self.select(laptop)

    def test_reconnect_gate(self) -> None:
        """Purpose: A fresh SSH connection must suspend stale grants.
        Input: A disconnected profile and a real receiver over local pipes.
        Output: Zero probes before the receipt. Only the new grant survives EOF.
        """
        self.publish({"blocked": "beta"})
        self.assertEqual(self.select("blocked"), "blocked")
        command = [
            sys.executable,
            "-B",
            "-c",
            (
                "from pathlib import Path; from bladerunner_acp import policy; "
                "policy._receive(Path.cwd(), ['blocked', 'allowed'])"
            ),
        ]
        env = {**os.environ, "PYTHONPATH": str(Path(policy.__file__).parent.parent)}
        with subprocess.Popen(
            command,
            cwd=self.root,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
            env=env,
        ) as child:
            try:
                policy._expect(child.stdout, "ready")
                with patch("bladerunner_acp.routing._probe") as probe:
                    with self.assertRaisesRegex(ValueError, "refresh in progress"):
                        self.select("local-auto")
                    probe.assert_not_called()
                for grants in [{"blocked": "beta"}, {"allowed": "alpha"}]:
                    rev = policy.revision(grants)
                    print(
                        json.dumps({"models": grants, "revision": rev}),
                        file=child.stdin,
                        flush=True,
                    )
                    policy._expect(child.stdout, rev)
                    self.assertEqual(
                        policy.read(self.root, required=True)["revision"], rev
                    )
                child.stdin.close()
                self.assertEqual(child.wait(timeout=5), 0)
            finally:
                if child.poll() is None:
                    child.terminate()
        with self.assertRaises(routing.Unavailable):
            self.select("blocked")
        self.assertEqual(self.select("allowed"), "allowed")

    def test_absent_corrupt_empty(self) -> None:
        with self.assertRaises(ValueError):
            self.select("allowed")
        self.publish({})
        with self.assertRaises(routing.Unavailable):
            self.select("allowed")
        path = self.root / policy.POLICY
        data = json.loads(path.read_text())
        data["models"]["allowed"] = "alpha"
        path.write_text(json.dumps(data))
        with self.assertRaises(ValueError):
            self.select("allowed")

    def test_stale_picker_and_turn(self) -> None:
        """Purpose: An old picker or saved session cannot override a revocation.
        Input: A stale ACP catalog and a server that claims all routes work.
        Output: No probe or dispatch, for each source and mode.
        """
        self.publish({"allowed": "alpha"})
        with (
            patch("hermes_cli.config.load_config", return_value=self.settings),
            patch("bladerunner_acp.profile", return_value=self.cfg),
            patch("bladerunner_acp.pool"),
            patch("bladerunner_acp.transport.pool"),
            patch("bladerunner_acp.policy.catalog", return_value=self.entries),
            patch("bladerunner_acp.routing._probe", return_value=True) as probe,
            patch("bladerunner_acp.Turn.prompt") as prompt,
        ):
            picker = routing.model_options("blocked")
            self.assertEqual(picker["model"], "")
            self.assertEqual(picker["providers"][0]["models"], ["allowed"])
            for source in ["cli", "cron", "a2a", "api_server", "bluebubbles"]:
                for requested in ["local-auto", "blocked"]:
                    agent = SimpleNamespace(
                        model=requested,
                        platform=source,
                        _acp_profile=self.cfg,
                        _acp_journal=None,
                    )
                    result = run_turn(agent, SimpleNamespace(messages=[]))
                    self.assertFalse(result["completed"])
                    self.assertEqual(result["api_calls"], 0)
            probe.assert_not_called()
            prompt.assert_not_called()

    def test_lock_and_mixed_mode(self) -> None:
        self.publish({"allowed": "alpha"})
        self.entries["allowed"] = {"requiresOAuth": True}
        with self.assertRaisesRegex(routing.Unavailable, "Sign in"):
            self.select("allowed")
        self.pools["local-auto"].append("openai-codex/test")
        with self.assertRaisesRegex(ValueError, "Local Or Codex"):
            self.select("local-auto")

    def test_isolated_login_and_signout(self) -> None:
        """Purpose: Exercise the device-code worker without real credentials.
        Input: A local command that checks its arguments and private home.
        Output: Approved, expired and logged-out states.
        """
        binary = self.root / "cli"
        binary.write_text("""#!/bin/sh
set -eu
test "$HOME" = "$BLADERUNNER_HOME"
if test "$*" = "logout --openai"; then
    touch "$HOME/signed-out"
    exit 0
fi
test "$*" = "login --openai --device-auth"
echo '  ABCD-1234' >&2
test ! -e "$HOME/expired"
""")
        binary.chmod(0o700)
        self.cfg.binary = str(binary)
        for expected in ["approved", "error"]:
            session = {}
            provider.login(self.cfg, session, threading.Lock())
            self.assertEqual(session["user_code"], "ABCD-1234")
            self.assertEqual(session["status"], expected)
            (self.root / "expired").touch()
        with patch("bladerunner_acp.provider.profile", return_value=self.cfg):
            provider.logout()
        self.assertTrue((self.root / "signed-out").exists())
