"""Purpose: Fence duplicate ingress, uncertain prompts and personal writes.
Input: A profile directory and a Hermes conversation ID.
Output: A private SQLite journal, shared across profile processes.
"""

import fcntl
import hashlib
import json
import sqlite3
import uuid
from collections.abc import Iterator
from contextlib import closing, contextmanager
from pathlib import Path


def digest(value: object) -> str:
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


class Journal:
    """Purpose: Commit intent before I/O. Keep unknown results for review.
    Input: A durable local database path and a session ID.
    Output: Durable prompt IDs, binding snapshots and effect receipts.
    """

    def __init__(self, root: Path, chat: str) -> None:
        self.root = root
        self.chat = chat
        self.path = root / "turns.sqlite"
        self.prompt = str(uuid.uuid4())
        with self.db() as db:
            db.executescript("""
                CREATE TABLE IF NOT EXISTS turns(
                    chat TEXT, origin TEXT, prompt TEXT UNIQUE, stage TEXT,
                    binding TEXT, outcome TEXT, PRIMARY KEY(chat, origin));
                CREATE TABLE IF NOT EXISTS agent_effort(
                    model TEXT PRIMARY KEY, effort TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS chat_effort(
                    chat TEXT PRIMARY KEY, model TEXT NOT NULL, effort TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS effects(
                    prompt TEXT, identity TEXT, receipt TEXT,
                    PRIMARY KEY(prompt, identity));
            """)

    @contextmanager
    def db(self) -> Iterator[sqlite3.Connection]:
        with closing(sqlite3.connect(self.path, timeout=10)) as db, db:
            db.row_factory = sqlite3.Row
            yield db

    @contextmanager
    def lease(self) -> Iterator[None]:
        with (self.root / f"{digest(self.chat)}.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            yield

    def claim(self, origin: str) -> dict | None:
        """Purpose: Prevent an automatic retry after a possible write.
        Input: A stable ingress key or a unique local submission ID.
        Output: A prior result or a new claim before the user row write.
        """
        with self.db() as db:
            row = db.execute(
                "SELECT * FROM turns WHERE chat=? AND origin=?", (self.chat, origin)
            ).fetchone()
            if row and row["stage"] == "recorded":
                return json.loads(row["outcome"])
            if row:
                raise RuntimeError(f"Review previous submission {row['prompt']}")
            db.execute(
                "INSERT INTO turns VALUES(?,?,?,'prepared',NULL,NULL)",
                (self.chat, origin, self.prompt),
            )
        return None

    def latest(self) -> sqlite3.Row | None:
        with self.db() as db:
            return db.execute(
                "SELECT * FROM turns WHERE chat=? AND binding IS NOT NULL "
                "ORDER BY rowid DESC LIMIT 1",
                (self.chat,),
            ).fetchone()

    def agent_efforts(self) -> dict[str, str]:
        """The database belongs to one agent profile, independent of chat IDs."""
        with self.db() as db:
            return dict(db.execute("SELECT model, effort FROM agent_effort"))

    def set_agent_effort(self, model: str, effort: str) -> None:
        with self.db() as db:
            if effort:
                db.execute(
                    "INSERT OR REPLACE INTO agent_effort VALUES(?,?)",
                    (model, effort),
                )
            else:
                db.execute("DELETE FROM agent_effort WHERE model=?", (model,))

    def effort(self) -> dict | None:
        with self.db() as db:
            row = db.execute(
                "SELECT model, effort FROM chat_effort WHERE chat=?", (self.chat,)
            ).fetchone()
        return dict(row) if row else None

    def set_effort(self, model: str, effort: str) -> None:
        with self.db() as db:
            if effort:
                db.execute(
                    "INSERT OR REPLACE INTO chat_effort VALUES(?,?,?)",
                    (self.chat, model, effort),
                )
            else:
                db.execute("DELETE FROM chat_effort WHERE chat=?", (self.chat,))

    def dispatch(self, binding: dict) -> None:
        with self.db() as db:
            changed = db.execute(
                "UPDATE turns SET stage='dispatched',binding=? WHERE prompt=? "
                "AND stage='prepared'",
                (json.dumps(binding), self.prompt),
            )
            if changed.rowcount != 1:
                raise RuntimeError("ACP prompt already dispatched")

    def record(self, result: dict, *, recovered: str | None = None) -> None:
        """Purpose: Publish a result only after the Hermes flush.
        Input: Public response fields and the accepted prompt ID.
        Output: A durable outcome unless an effect still has no receipt.
        """
        fields = (
            "completed",
            "partial",
            "interrupted",
            "error",
            "final_response",
            "agent_persisted",
            "stop_reason",
        )
        prompt = recovered or self.prompt
        with self.db() as db:
            db.execute("BEGIN IMMEDIATE")
            if db.execute(
                "SELECT 1 FROM effects WHERE prompt=? AND receipt IS NULL", (prompt,)
            ).fetchone():
                raise RuntimeError(f"Unconfirmed personal action. Review {prompt}")
            db.execute(
                "UPDATE turns SET stage='recorded',outcome=? WHERE prompt=?",
                (json.dumps({k: result.get(k) for k in fields}), prompt),
            )

    def review(self) -> None:
        with self.db() as db:
            db.execute(
                "UPDATE turns SET stage='review' WHERE prompt=? AND stage!='recorded'",
                (self.prompt,),
            )

    def effect(self, name: str, arguments: dict, invoke) -> str:
        """Purpose: Collapse identical personal writes within one prompt.
        Input: An operation and its validated arguments.
        Output: The first receipt. An interrupted write must wait for review.
        """
        identity = digest([name, arguments])
        key = (self.prompt, identity)
        with self.db() as db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT receipt FROM effects WHERE prompt=? AND identity=?", key
            ).fetchone()
            if row:
                if row[0] is None:
                    raise RuntimeError("Personal write pending review")
                return row[0]
            db.execute("INSERT INTO effects VALUES(?,?,NULL)", key)
        result = invoke()
        with self.db() as db:
            db.execute(
                "UPDATE effects SET receipt=? WHERE prompt=? AND identity=?",
                (result, *key),
            )
        return result
