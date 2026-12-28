"""Purpose: Store the owner's public passkey credentials on the gateway.
Input: A private profile directory and a site-specific owner handle.
Output: Durable public keys and their last accepted counters.
"""

import sqlite3
from contextlib import closing
from dataclasses import dataclass
from pathlib import Path

from fido2.webauthn import AttestedCredentialData


@dataclass(frozen=True)
class Credentials:
    """Access only credentials for this site and password generation."""

    path: Path
    owner: bytes

    def list_keys(self) -> list[AttestedCredentialData]:
        if not self.path.exists():
            return []
        with closing(sqlite3.connect(self.path)) as db:
            rows = db.execute("SELECT data FROM keys WHERE owner = ?", (self.owner,))
            return [AttestedCredentialData(data) for (data,) in rows]

    def add(self, key: AttestedCredentialData, counter: int) -> None:
        """Create the store only after the first successful owner verification."""
        self.path.touch(mode=0o600, exist_ok=True)
        with closing(sqlite3.connect(self.path)) as db, db:
            db.execute(
                "CREATE TABLE IF NOT EXISTS keys (owner BLOB NOT NULL, "
                "id BLOB PRIMARY KEY, data BLOB NOT NULL, counter INTEGER NOT NULL)"
            )
            db.execute(
                "INSERT INTO keys VALUES (?, ?, ?, ?)",
                (self.owner, key.credential_id, bytes(key), counter),
            )

    def advance(self, key: AttestedCredentialData, counter: int) -> None:
        """Accept zero for synced credentials. Reject a repeated positive counter."""
        with closing(sqlite3.connect(self.path)) as db, db:
            updated = db.execute(
                "UPDATE keys SET counter = ? WHERE owner = ? AND id = ? "
                "AND data = ? AND (counter < ? OR (counter = 0 AND ? = 0))",
                (counter, self.owner, key.credential_id, bytes(key), counter, counter),
            )
            if updated.rowcount != 1:
                raise ValueError("Credential unavailable or counter did not advance")
