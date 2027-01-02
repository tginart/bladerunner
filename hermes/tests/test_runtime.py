"""Purpose: Check the profile and recovery boundaries without external accounts.
Input: Temporary legacy profiles and simulated ACP callbacks.
Output: Assertions for private import, queue review and crash recovery.
"""

import argparse
import asyncio
import json
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

from bladerunner_acp import migration
from bladerunner_acp.journal import Journal
from bladerunner_acp.services import decide, mcp
from bladerunner_acp.session import Turn


class RuntimeTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.journal = Journal(self.root, "chat")

    def test_interrupted_action_requires_review(self) -> None:
        journal = self.journal
        journal.claim("event")
        journal.dispatch({"sid": "a"})
        with self.assertRaises(TimeoutError):
            journal.effect("send", {}, lambda: (_ for _ in ()).throw(TimeoutError()))
        journal.review()
        retry = Journal(self.root, "chat")
        with self.assertRaisesRegex(RuntimeError, "Review"):
            retry.claim("event")
        with self.assertRaisesRegex(RuntimeError, "Unconfirmed"):
            journal.record({"completed": True})
        with self.assertRaisesRegex(RuntimeError, "pending"):
            journal.effect("send", {}, lambda: self.fail("repeat"))
        self.assertEqual(retry.latest()["stage"], "review")
        with journal.lease(), self.assertRaises(BlockingIOError), retry.lease():
            self.fail("Concurrent admission")

    def test_write_receipts_and_duplicate_event(self) -> None:
        journal = self.journal
        journal.claim("event")
        journal.dispatch({"sid": "a"})
        journal.effect("create", {"id": 1}, lambda: "first")
        self.assertEqual(journal.effect("create", {"id": 1}, lambda: "second"), "first")
        journal.record({"completed": True})
        self.assertTrue(Journal(self.root, "chat").claim("event")["completed"])

    def test_cancel_and_replay(self) -> None:
        sent = []
        session = SimpleNamespace(
            peer=SimpleNamespace(cfg=None, send=sent.append),
            sid="chat",
            discovered=None,
        )
        turn = Turn(session, None, None, self.journal)
        session.current = turn
        turn.active = True
        turn.cancel()
        turn.cancel()
        self.assertEqual([m["method"] for m in sent], ["session/cancel"])
        self.assertEqual(
            decide(turn, {"options": []})["outcome"]["outcome"], "cancelled"
        )
        self.assertIn(
            "error",
            mcp(
                turn,
                {"id": 2, "method": "tools/call", "params": {"name": "send_message"}},
            ),
        )
        for pid in ["other", "matching"]:
            turn.events.put(
                (
                    "session/update",
                    {
                        "_meta": {"promptId": pid},
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"text": pid},
                        },
                    },
                )
            )
        turn.events.put(
            (
                "_x.ai/session/update",
                {
                    "update": {
                        "sessionUpdate": "turn_completed",
                        "prompt_id": "matching",
                        "stop_reason": "end_turn",
                    }
                },
            )
        )
        turn.drain("matching")
        self.assertEqual(turn.final_text, "matching")
        self.assertEqual(turn.stop, "end_turn")

    def test_watch(self) -> None:
        from bladerunner_acp.gateway import valid_watch, watch

        async def exercise() -> None:
            cfg = SimpleNamespace(home=self.root, root=self.root, workspace=self.root)
            argv = ["/bin/echo", "event"]
            self.assertTrue(valid_watch(argv))
            self.assertFalse(valid_watch("tail -F log"))
            task = asyncio.create_task(watch(cfg, argv))
            try:
                for _ in range(100):
                    files = list((self.root / "inbox").glob("*.json"))
                    if files:
                        self.assertEqual(
                            json.loads(files[0].read_text())["event"], "event\n"
                        )
                        return
                    await asyncio.sleep(0.02)
                self.fail("Missing event")
            finally:
                task.cancel()
                with self.assertRaises(asyncio.CancelledError):
                    await task

        asyncio.run(exercise())

    def test_import(self) -> None:
        """Purpose: Rehearse offline import without any service process.
        Input: A Chief, a worker, two sessions and a queue with three sources.
        Output: A staged profile with paused duties. The source remains intact.
        """
        from cron.jobs import list_jobs, use_cron_store

        source, snapshot, new = (
            self.root / name for name in ["legacy", "export", "new"]
        )
        workspace = self.root / "work"
        workspace.mkdir()
        agents = []
        for name in ("Chief", "Dev"):
            sid = "sid-" + name
            agents.append(
                {
                    "id": sid,
                    "name": name,
                    "active": True,
                    "chief": name == "Chief",
                    "cwd": str(workspace),
                }
            )
            folder = source / "assistants" / name.lower()
            (folder / "memory").mkdir(parents=True)
            (folder / "memory/MEMORY.md").write_text("# Memory\none\none\ntwo\n")
            (folder / "HEARTBEAT.md").write_text("# Checklist\ncheck the build\n")
            (folder / "config.toml").write_text(
                'heartbeat_minutes=30\n[[monitor]]\nname="build"\nprompt="Check"\n'
                'every_minutes=15\n[[watch]]\ncommand="tail -F log"\ndescription="logs"\n'
            )
            history = source / "sessions" / "work" / sid
            history.mkdir(parents=True)
            (history / "summary.json").write_text('{"current_model_id":"local"}')
        (folder / "review").mkdir()
        (folder / "review/t.txt").write_text("task")
        hub = source / "hubs/assistants"
        hub.mkdir(parents=True)
        migration.write_json(
            hub / "hub.json",
            {
                "name": "assistants",
                "assistants": True,
                "assignments": {sid: ["unclaimed"]},
                "assignments_in_flight": {sid: "claimed"},
            },
        )
        migration.write_json(source / "assistants/registry.json", agents)
        original = migration.checksums(source)
        migration.export(source, snapshot, dry_run=True)
        self.assertFalse(snapshot.exists())
        migration.export(source, snapshot, dry_run=False)
        migration.restore(snapshot, new, dry_run=True)
        self.assertFalse(new.exists())
        migration.restore(snapshot, new, dry_run=False)
        self.assertEqual((new / "chief").read_text().strip(), "chief")
        chief, dev = new / "profiles/chief", new / "profiles/dev"
        self.assertEqual((dev / "memories/MEMORY.md").read_text(), "one\n§\ntwo")
        self.assertEqual((dev / "legacy/profile/review/t.txt").read_text(), "task")
        with use_cron_store(chief):
            jobs = list_jobs(include_disabled=True)
            self.assertEqual(len(jobs), 3)
            self.assertTrue(all(not j["enabled"] for j in jobs))
        activate = argparse.Namespace(action="activate", dry_run=False)
        with self.assertRaisesRegex(ValueError, "unresolved"):
            migration.settle(dev, activate)
        pending = json.loads((dev / "pending.json").read_text())
        self.assertEqual(len(pending), 3)
        for item in pending:
            migration.settle(
                dev,
                argparse.Namespace(
                    action="settle", dry_run=False, item=item, decision="discarded"
                ),
            )
        migration.settle(dev, activate)
        migration.settle(chief, activate)
        cfg = SimpleNamespace(home=chief, name="chief", delegates=["dev"])
        with self.assertRaises(PermissionError):
            migration.delegate(cfg, "dev", "task")
        settings = json.loads((dev / "config.yaml").read_text())
        settings["bladerunner"]["chief"] = "chief"
        migration.write_json(dev / "config.yaml", settings)
        self.assertIn("Queued", migration.delegate(cfg, "dev", "task"))
        migration.restore(snapshot, new, dry_run=False)
        self.assertEqual(json.loads((dev / "config.yaml").read_text()), settings)
        self.assertEqual(original, migration.checksums(source))
        (snapshot / "registry.json").write_text("[]")
        with self.assertRaisesRegex(ValueError, "changed"):
            migration.restore(snapshot, new, dry_run=False)
