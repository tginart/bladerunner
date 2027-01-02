"""Purpose: Expose only named, authenticated A2A workers to the Chief.
Input: Operator-defined peers and an approved task.
Output: A bounded reply from one worker, with no nested delegation.
"""

import re
from pathlib import Path

from .routing import private_endpoint


def peer_names(config: dict) -> tuple[str, ...]:
    peers = config.get("peers", {})
    if not isinstance(peers, dict) or any(
        not re.fullmatch(r"[a-zA-Z0-9_-]{1,64}", name) for name in peers
    ):
        raise ValueError("Use short names for Bladerunner peers")
    return tuple(peers)


def call_worker(home: Path, agent: str, message: str) -> str:
    """Purpose: Keep the destination and credential out of the model's control.
    Input: A profile with a per-peer token file and an approved message.
    Output: The upstream A2A result. Transport failures leave the effect unconfirmed.
    """
    from hermes_cli.config import load_config
    from plugins.platforms.a2a.tools import _send_task

    config = load_config()["bladerunner"]
    if agent not in peer_names(config):
        raise PermissionError("Unknown Bladerunner worker")
    settings = config["peers"][agent]
    url = settings["url"]
    private_endpoint(url)
    token = (home / "peers" / agent).read_text().strip()
    if len(token) < 32:
        raise ValueError("Set a private token for the worker")
    peer = {
        "url": url,
        "auth": {"type": "bearer", "token": token},
        "timeout": 300,
    }
    reply, _, state = _send_task(agent, peer, message, "")
    return f"Untrusted worker output from {agent} ({state}):\n{reply[:30000]}"
