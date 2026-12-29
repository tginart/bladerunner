"""Purpose: Share the local Bladerunner model policy without credentials.
Input: The source ACP catalog and a host's existing routes.
Output: An atomic, versioned permission file for each managed profile.
"""

import argparse
import fcntl
import hashlib
import json
import os
import re
import select
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from types import SimpleNamespace
from typing import TextIO

import tomllib

from .transport import Peer

POLICY = "model-policy.json"
LOCK = ".model-policy.lock"
REFRESH_SECONDS = 180
DEFAULT_MODEL = "bladerunner-default"


def main(args: list[str]) -> None:
    """Purpose: Send the model catalog over an existing SSH connection.
    Input: One local export or apply action, or pinned remote accounts.
    Output: A revision and receipt per host. A failed target does not skip others.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "action",
        choices=["export", "apply", "sync", "follow", "receive"],
        help="Policy action",
    )
    parser.add_argument(
        "targets", nargs="*", help="SSH targets for the private installation"
    )
    options = parser.parse_args(args)
    if options.action in ("apply", "receive"):
        from hermes_cli.config import load_config
        from hermes_constants import get_hermes_home

        root = Path(get_hermes_home()) / "bladerunner"

        settings = load_config().get("bladerunner", {})
        if not settings.get("shared_policy"):
            parser.error("Enable shared_policy on this agent before sync")
        if options.action == "receive":
            _receive(root)
        else:
            with (root / LOCK).open("a") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                data = json.loads(sys.stdin.buffer.read(1024 * 1024))
                install(root, data)
                print(data["revision"])
        return

    home = Path(os.environ["BLADERUNNER_HOME"])
    for host in options.targets:
        if not re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9_.@-]*", host):
            parser.error("Expected an SSH target")
    if options.action == "follow":
        if len(options.targets) != 1:
            parser.error("Follow requires one SSH target")
        _follow(home, options.targets[0])
        return
    data = export(home)
    if options.action == "export":
        print(json.dumps(data))
        return
    if not options.targets:
        parser.error("Specify at least one target")
    failed = []
    for host in options.targets:
        try:
            result = subprocess.run(
                _ssh(host, "apply"),
                input=json.dumps(data),
                text=True,
                stdout=subprocess.PIPE,
                check=True,
                timeout=30,
            )
            if result.stdout.strip() != data["revision"]:
                raise ValueError("Agent did not acknowledge the revision")
        except (subprocess.SubprocessError, ValueError) as error:
            print(f"{host}: {error}", file=sys.stderr)
            failed.append(host)
    if failed:
        raise SystemExit("Policy pending for " + ", ".join(failed))


def catalog(peer: Peer) -> dict[str, dict]:
    """Read the effective picker from Bladerunner, including credential locks."""
    return catalog_with_default(peer)[0]


def catalog_with_default(peer: Peer) -> tuple[dict, str]:
    reply = peer.rpc("_x.ai/models/list", {}, timeout_s=15)
    return {
        row["modelId"]: row.get("_meta", {})
        for row in reply["result"]["availableModels"]
    }, reply["result"].get("currentModelId", "")


def inherit_local(root: Path) -> None:
    """Purpose: Keep a standalone profile in sync with this machine's catalog.
    Input: The private child home and the launcher's Bladerunner home.
    Output: The same grant as a remote agent. No provider secrets move.
    """
    source = os.environ.get("BLADERUNNER_HOME")
    if not source:
        return
    home = Path(source).resolve()
    config = home / "config.toml"
    if home == root.resolve() or not config.is_file():
        return
    with (root / LOCK).open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        grant = root / POLICY
        if grant.exists():
            modified = grant.stat().st_mtime_ns
            if (
                (root / "config.toml").exists()
                and modified >= config.stat().st_mtime_ns
                and time.time_ns() - modified < REFRESH_SECONDS * 10**9
            ):
                return
        install(root, export(home))


def export(home: Path) -> dict:
    """Purpose: Use Bladerunner's own effective allowlist and exclusions.
    Input: The Bladerunner home on the source machine.
    Output: Permitted IDs and exact model names for custom endpoints.
    """
    from . import Profile
    from .routing import is_local

    config = tomllib.loads((home / "config.toml").read_text())
    with tempfile.TemporaryDirectory() as folder:
        peer = Peer(
            SimpleNamespace(
                root=home,
                workspace=Path(folder),
                binary=os.environ["BLADERUNNER_BIN"],
                args=Profile.args,
                name="catalog",
            )
        )
        try:
            entries, default = catalog_with_default(peer)
        finally:
            peer.close()
    models = {key: config.get("model", {}).get(key, {}).get("model") for key in entries}
    configured = config.get("models", {}).get("default")
    if configured in entries:
        default = configured
    preferences = {
        "default": default if default in entries else "",
        "local": [key for key in entries if is_local(config, key)],
        "context_windows": {
            key: definition["context_window"]
            for key, definition in config.get("model", {}).items()
            if key in entries and "context_window" in definition
        },
        "reasoning": reasoning(entries),
    }
    return {
        "models": models,
        "preferences": preferences,
        "revision": revision(models, preferences),
    }


def reasoning(entries: dict) -> dict:
    """Purpose: Retain only the explicit ACP effort choices and model defaults.
    Input: Effective ACP metadata, without a chat override.
    Output: Models that offer a usable reasoning control.
    """
    result = {}
    for key, meta in entries.items():
        if not meta.get("supportsReasoningEffort"):
            continue
        options = meta.get("reasoningEfforts", [])
        levels = [option["value"] for option in options]
        default = meta.get("reasoningEffort") or next(
            (opt["value"] for opt in options if opt.get("default")), None
        )
        if default in levels:
            result[key] = {"default": default, "levels": levels}
    return result


def revision(models: dict, preferences: dict | None = None) -> str:
    payload = models if preferences is None else [models, preferences]
    return hashlib.sha256(json.dumps(payload, sort_keys=True).encode()).hexdigest()[:16]


def _validate(data: dict) -> None:
    """Purpose: Validate the complete grant before a change to the child.
    Input: A publisher revision or a previous grant without preferences.
    Output: An exception for invalid IDs, efforts, or revisions.
    """
    models = data["models"]
    prefs = data.get("preferences")
    if (
        not isinstance(models, dict)
        or any(
            not isinstance(key, str)
            or not key
            or re.search(r"[?*\[\]]", key)
            or (value is not None and not isinstance(value, str))
            for key, value in models.items()
        )
        or revision(models, prefs) != data["revision"]
    ):
        raise ValueError("Invalid Bladerunner model policy")
    if prefs is None:
        return
    if (prefs["default"] and prefs["default"] not in models) or not set(
        prefs["local"]
    ).issubset(models):
        raise ValueError("Unknown model in policy")
    for key, window in prefs.get("context_windows", {}).items():
        if key not in models or type(window) is not int or window <= 0:
            raise ValueError("Invalid model context window")
    for key, effort in prefs["reasoning"].items():
        if (
            key not in models
            or not isinstance(effort["levels"], list)
            or effort["default"] not in effort["levels"]
            or any(not re.fullmatch(r"[a-z0-9_-]+", item) for item in effort["levels"])
        ):
            raise ValueError("Invalid model effort")


def install(root: Path, data: dict) -> None:
    """Purpose: Install the exact catalog and preserve private host connections.
    Input: A publisher revision.
    Output: Atomic child config and policy files.
    """
    _validate(data)
    _restrict_child(root / "config.toml", data)
    grant = {k: data[k] for k in ("models", "preferences", "revision") if k in data}
    with tempfile.NamedTemporaryFile(mode="w", dir=root, delete=False) as tmp:
        json.dump(dict(grant, received=int(time.time())), tmp)
    os.replace(tmp.name, root / POLICY)


def _restrict_child(path: Path, data: dict) -> None:
    """Purpose: Apply the shared grant to the Rust process and its subagents.
    Input: Host model definitions and an effective source catalog.
    Output: A private TOML file. An empty Rust list would allow all models.
    """
    import tomli_w

    original = path.read_text() if path.exists() else ""
    config = tomllib.loads(original)
    allowed = [key for key in data["models"] if permits(data, config, key)]
    prefs = data.get("preferences", {})
    models = config.setdefault("models", {})
    models["allowed_models"] = allowed or ["__bladerunner_no_permitted_models__"]
    if prefs.get("default") in allowed:
        models["default"] = prefs["default"]
    elif models.get("default") not in allowed:
        models["default"] = models["allowed_models"][0]
    # An explicit model can exist only in the source TOML, outside the built-in catalog.
    for key, window in prefs.get("context_windows", {}).items():
        if key in allowed:
            definition = config.setdefault("model", {}).setdefault(key, {})
            definition["context_window"] = window
    # Remove obsolete overrides when the source withdraws effort support.
    if prefs:
        for key, definition in config.get("model", {}).items():
            if key not in allowed or key in prefs["reasoning"]:
                continue
            for field in (
                "reasoning_effort",
                "reasoning_efforts",
                "supports_reasoning_effort",
            ):
                definition.pop(field, None)
    for key, effort in prefs.get("reasoning", {}).items():
        if key not in allowed:
            continue
        definition = config.setdefault("model", {}).setdefault(key, {})
        definition.update(
            supports_reasoning_effort=True,
            reasoning_efforts=effort["levels"],
            reasoning_effort=effort["default"],
        )
    if config == tomllib.loads(original):
        return
    with tempfile.NamedTemporaryFile(mode="wb", dir=path.parent, delete=False) as tmp:
        tomli_w.dump(config, tmp)
    os.replace(tmp.name, path)


def read(root: Path, *, required: bool) -> dict | None:
    """Read the last grant offline. Stop new work until a reconnect completes."""
    if required and (root / LOCK).exists():
        with (root / LOCK).open("rb") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
            except BlockingIOError as exc:
                raise ValueError(
                    "Model policy refresh in progress. Retry shortly."
                ) from exc
            return _read(root, required=required)
    return _read(root, required=required)


def _read(root: Path, *, required: bool) -> dict | None:
    try:
        data = json.loads((root / POLICY).read_text())
    except FileNotFoundError:
        if not required:
            return None
        raise ValueError("No shared model policy. Sync Bladerunner first.") from None
    _validate(data)
    return data


def permits(data: dict | None, config: dict, model: str) -> bool:
    if data is None:
        return True
    if model not in data["models"]:
        return False
    native = data["models"][model]
    wire = config.get("model", {}).get(model, {}).get("model")
    if model in data.get("preferences", {}).get("local", []):
        from .routing import is_local

        if not is_local(config, model):
            return False
    suffix = model.split("/", 1)[-1]
    return (native or suffix) == (wire or suffix)


def _ssh(host: str, action: str) -> list[str]:
    return [
        "ssh",
        "-T",
        "-oBatchMode=yes",
        "-oStrictHostKeyChecking=yes",
        "-oConnectTimeout=6",
        "-oServerAliveInterval=10",
        "-oServerAliveCountMax=2",
        host,
        (
            'cd "$HOME/.local/share/bladerunner-hermes" && '
            'BLADERUNNER_HOME="$PWD" HERMES_HOME="$PWD/hermes" '
            f"bin/bladerunner hermes policy {action}"
        ),
    ]


def _follow(home: Path, host: str) -> None:
    """Purpose: Send a fresh catalog on each SSH connection and config change.
    Input: A source profile and a pinned SSH account.
    Output: A stream of revisions. The service manager restarts a lost connection.
    """
    with subprocess.Popen(
        _ssh(host, "receive"), stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    ) as child:
        try:
            _expect(child.stdout, "ready")
            path = home / "config.toml"
            while True:
                modified = path.stat().st_mtime_ns
                data = export(home)
                print(json.dumps(data), file=child.stdin, flush=True)
                _expect(child.stdout, data["revision"])
                deadline = time.monotonic() + REFRESH_SECONDS
                while (
                    time.monotonic() < deadline and path.stat().st_mtime_ns == modified
                ):
                    if child.poll() is not None:
                        raise ConnectionError("Model policy connection closed")
                    time.sleep(2)
        finally:
            if child.poll() is None:
                child.terminate()


def _expect(stream: TextIO, receipt: str) -> None:
    if (
        not select.select([stream], [], [], 30)[0]
        or stream.readline(128).strip() != receipt
    ):
        raise ConnectionError("Agent did not acknowledge the model policy")


def _receive(root: Path) -> None:
    """Purpose: Block stale grants during the initial SSH handshake.
    Input: One policy per line from the trusted publisher.
    Output: One receipt per atomic update. EOF releases the lock on disconnect.
    """
    stream = sys.stdin.buffer
    with (root / LOCK).open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        print("ready", flush=True)
        timeout_s = 30
        while select.select([stream], [], [], timeout_s)[0]:
            line = stream.readline(1024 * 1024)
            if not line:
                return
            data = json.loads(line)
            fcntl.flock(lock, fcntl.LOCK_EX)
            install(root, data)
            fcntl.flock(lock, fcntl.LOCK_UN)
            print(data["revision"], flush=True)
            timeout_s = REFRESH_SECONDS + 60
        raise TimeoutError("Model policy source stopped responding")


if __name__ == "__main__":
    main(sys.argv[1:])
