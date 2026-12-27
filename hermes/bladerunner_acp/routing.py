"""Purpose: Select an available model before the first prompt byte leaves Hermes.
Input: Profile model IDs, ordered pools, and the private Bladerunner model catalog.
Output: One concrete ACP model ID. No request retries after dispatch.
"""

import http.client
import ipaddress
import json
import logging
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.parse import SplitResult, urlsplit

import tomllib

from . import policy

LOGGER = logging.getLogger(__name__)


class Unavailable(Exception):
    """No model in the requested pool currently serves its configured ID."""


def model_options(current: str) -> dict:
    """Purpose: Expose approved routes and modes for the active profile.
    Input: A saved model ID, which may no longer be allowed.
    Output: The picker inventory without stale or unapproved selections.
    """
    from hermes_cli.config import load_config

    from . import profile
    from .transport import pool

    config = load_config()
    settings = config.get("bladerunner", {})
    default = config["model"]["default"]
    pools = settings.get("model_pools", {})
    names = list(dict.fromkeys([default, *settings.get("models", []), *pools]))
    cfg = profile()
    entries = policy.catalog(pool().get(cfg))
    routes = _routes(cfg.root, entries, required=cfg.managed)
    offered = [
        name for name in names if any(m in routes for m in pools.get(name, [name]))
    ]
    return {
        "model": current if current in offered else "",
        "provider": "bladerunner",
        "providers": [
            {
                "slug": "bladerunner",
                "name": "Bladerunner",
                "is_current": True,
                "authenticated": any(_unlocked(entries[k]) for k in routes),
                "is_user_defined": False,
                "models": offered,
            }
        ],
    }


def _routes(root: Path, entries: dict, *, required: bool) -> dict:
    config = _load(root)
    data = policy.read(root, required=required)
    return {
        key: meta for key, meta in entries.items() if policy.permits(data, config, key)
    }


def _unlocked(meta: dict) -> bool:
    return not (meta.get("requiresOAuth") or meta.get("requiresApiKey"))


def _load(root: Path) -> dict:
    path = root / "config.toml"
    return tomllib.loads(path.read_text()) if path.exists() else {}


def select_model(
    root: Path, requested: str, pools: dict, *, entries: dict, managed: bool = False
) -> str:
    """Purpose: Authorize before a probe, including resumed chats.
    Input: Requested model or mode, child catalog, host routes and policy.
    Output: One unlocked route. Only an explicit mixed mode can use Codex.
    """
    routes = _routes(root, entries, required=managed)
    if requested not in pools:
        if requested not in routes:
            raise Unavailable("Model is no longer permitted. Choose another model.")
        if not _unlocked(routes[requested]):
            raise Unavailable("Sign in to the selected provider in Connections.")
        return requested
    choices = pools[requested]
    if (
        not isinstance(choices, list)
        or not 1 <= len(choices) <= 12
        or not all(isinstance(name, str) and name for name in choices)
    ):
        raise ValueError("Each model pool needs 1 to 12 model IDs")
    cloud = choices[-1] if choices[-1].startswith("openai-codex/") else None
    local = choices[:-1] if cloud else choices
    if (
        not local
        or any(name.startswith("openai-codex/") for name in local)
        or (cloud and requested != "local-or-codex")
    ):
        raise ValueError("Only Local Or Codex may use a final Codex fallback")
    local = [k for k in local if k in routes and _unlocked(routes[k])]
    config = _load(root)
    with ThreadPoolExecutor(max_workers=max(1, len(local))) as workers:
        ready = list(workers.map(lambda name: _available(name, config), local))
    for name, online in zip(local, ready):
        if online:
            return name
    if cloud and cloud in routes and _unlocked(routes[cloud]):
        return cloud
    raise Unavailable(
        f"No permitted model available for {requested}. Check hosts and sign-in."
    )


def status(chat: str = "") -> dict:
    """Purpose: Report the active profile's eligible routes and live availability.
    Input: The caller's profile context. Never return URLs or credentials.
    Output: The policy revision, mode membership and exact local model health.
    """
    from hermes_cli.config import load_config

    from . import profile
    from .transport import pool

    cfg = profile()
    settings = load_config().get("bladerunner", {})
    config = _load(cfg.root)
    data = policy.read(cfg.root, required=cfg.managed)
    routes = _routes(cfg.root, policy.catalog(pool().get(cfg)), required=cfg.managed)
    states = {}
    names = [
        *settings.get("models", []),
        *[
            name
            for members in settings.get("model_pools", {}).values()
            for name in members
        ],
    ]
    for key in dict.fromkeys(names):
        if key not in routes:
            continue
        if not _unlocked(routes[key]):
            states[key] = "Sign in required"
        elif key.startswith("openai-codex/"):
            states[key] = "Signed in · access unverified"
        else:
            states[key] = "Available" if _available(key, config) else "Offline"
    last = None
    if chat and (cfg.root / "turns.sqlite").exists():
        from .journal import Journal

        row = Journal(cfg.root, chat).latest()
        if row and row["stage"] == "recorded":
            last = json.loads(row["binding"]).get("model")
    return {
        "last": last,
        "agent": cfg.name,
        "models": states,
        "policy": data["revision"] if data else None,
        "received": data["received"] if data else None,
        "modes": {
            k: [m for m in v if m in states]
            for k, v in settings.get("model_pools", {}).items()
        },
    }


def private_endpoint(url: str) -> SplitResult:
    """Accept literal loopback and Tailscale addresses without DNS or redirects."""
    parsed = urlsplit(url)
    host = ipaddress.ip_address(parsed.hostname or "")
    if (
        parsed.scheme not in ("http", "https")
        or parsed.username is not None
        or parsed.query
        or parsed.fragment
        or not (
            host.is_loopback
            or host in ipaddress.ip_network("100.64.0.0/10")
            or host in ipaddress.ip_network("fd7a:115c:a1e0::/48")
        )
    ):
        raise ValueError("Use a loopback or Tailscale IP endpoint")
    return parsed


def _available(name: str, config: dict) -> bool:
    """Purpose: Verify that the server actually has the requested model loaded.
    Input: One compatible local API and its optional key or file credential.
    Output: False on timeout, denied access, or a stale model ID.
    """
    try:
        return _probe(name, config)
    except (KeyError, ValueError, TypeError, OSError, IndexError):
        LOGGER.warning("Invalid local configuration for %s", name)
        return False


def _probe(name: str, config: dict) -> bool:
    model = config["model"][name]
    url = private_endpoint(model["base_url"])
    key = model.get("api_key", "")
    if provider := model.get("auth_provider"):
        auth = config["auth_provider"][provider]
        if auth["command"] != "/bin/cat" or len(auth["args"]) != 1:
            raise ValueError("Model probes support only file credentials")
        try:
            key = Path(auth["args"][0]).read_text().strip()
        except OSError:
            LOGGER.warning("Missing model credential for %s", name)
            return False
        if not key:
            return False
    headers = {"Authorization": f"Bearer {key}"} if key else {}
    client = (
        http.client.HTTPSConnection
        if url.scheme == "https"
        else http.client.HTTPConnection
    )
    conn = client(url.hostname, url.port, timeout=1.5)
    try:
        conn.request("GET", url.path.rstrip("/") + "/models", headers=headers)
        reply = conn.getresponse()
        if reply.status != 200:
            return False
        data = json.loads(reply.read(1024 * 1024))
        return any(item["id"] == model["model"] for item in data["data"])
    except (OSError, http.client.HTTPException, ValueError, KeyError, TypeError):
        LOGGER.info("Model probe unavailable for %s", name)
        return False
    finally:
        conn.close()
