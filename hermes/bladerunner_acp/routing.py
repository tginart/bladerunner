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
from .journal import Journal
from .transport import Peer

LOGGER = logging.getLogger(__name__)


class Unavailable(Exception):
    """No model in the requested pool currently serves its configured ID."""


def model_options(current: str, *, include_pools: bool = False) -> dict:
    """Purpose: List concrete models. Keep saved routing choices valid for old sessions.
    Input: A saved model ID, which may no longer be allowed.
    Output: The picker inventory without stale or unapproved selections.
    """
    from hermes_cli.config import load_config

    from . import profile
    from .transport import pool

    config = load_config()
    settings = config.get("bladerunner", {})
    cfg = profile()
    peer = pool().get(cfg)
    entries = policy.catalog(peer)
    routes = _routes(cfg.root, entries, required=cfg.managed)
    offered = list(routes)
    data = policy.read(cfg.root, required=cfg.managed)
    host = _load(cfg.root)
    pools = rules(settings, host, routes, data)
    if current == policy.DEFAULT_MODEL:
        current = default_model(host, data, peer)
    modes = []
    for name, members in pools.items():
        eligible = [key for key in members if key in offered]
        if eligible:
            modes.append(name)
        if name in ("local-auto", "local-or-codex"):
            modes.extend(
                f"{name}@{key}"
                for key in eligible
                if not key.startswith("openai-codex/")
            )
    return {
        "model": current if current in offered or current in modes else "",
        "provider": "bladerunner",
        "providers": [
            {
                "slug": "bladerunner",
                "name": "Bladerunner",
                "is_current": True,
                "authenticated": any(_unlocked(entries[k]) for k in routes),
                "is_user_defined": False,
                "models": offered + modes if include_pools else offered,
            }
        ],
    }


def is_local(config: dict, key: str) -> bool:
    url = config.get("model", {}).get(key, {}).get("base_url")
    if not url or key.startswith("openai-codex/"):
        return False
    try:
        private_endpoint(url)
    except ValueError:
        return False
    return True


def default_model(config: dict, data: dict | None, peer: Peer) -> str:
    prefs = (data or {}).get("preferences", {})
    return (
        prefs.get("default")
        or config.get("models", {}).get("default")
        or policy.catalog_with_default(peer)[1]
    )


def rules(settings: dict, config: dict, entries: dict, data: dict | None) -> dict:
    """Purpose: Build rules separately from the concrete model list.
    Input: A host config, eligible models and the current policy.
    Output: Local priority and an optional explicit Codex fallback.
    """
    legacy = settings.get("model_pools", {})
    if "preferences" not in (data or {}) and legacy:
        return legacy
    order = dict.fromkeys([*legacy.get("local-auto", []), *entries])
    local = [k for k in order if k in entries and is_local(config, k)]
    if not local:
        return {}
    modes = {"local-auto": local}
    fallback = (
        settings.get("default_codex")
        or (data or {}).get("preferences", {}).get("default")
        or config.get("models", {}).get("default", "")
    )
    if fallback.startswith("openai-codex/") and fallback in entries:
        modes["local-or-codex"] = [*local, fallback]
    return modes


def effort_choices(entries: dict, data: dict | None, journal: Journal | None) -> dict:
    """Purpose: Keep agent choices separate from the shared model defaults.
    Input: The ACP catalog, source policy and the local agent journal.
    Output: Only levels that both the source and the child support.
    """
    supported = policy.reasoning(entries)
    source = (data or {}).get("preferences", {}).get("reasoning", supported)
    result = {}
    overrides = journal.agent_efforts() if journal else {}
    for key, choices in source.items():
        levels = supported.get(key, {}).get("levels", [])
        if choices["default"] in levels:
            result[key] = {
                "default": choices["default"],
                "levels": [v for v in choices["levels"] if v in levels],
            }
            if overrides.get(key) in result[key]["levels"]:
                result[key]["agentDefault"] = overrides[key]
    return result


def preferred_model(value: str, modes: dict) -> str:
    rule, _, key = value.partition("@")
    if rule in ("local-auto", "local-or-codex"):
        return key or next(iter(modes.get(rule, [])), "")
    return value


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
    # Keep the rule and preferred model in the existing per-chat selection.
    # Only a configured member can move to the front of an approved pool.
    rule, separator, preferred = requested.partition("@")
    if (
        separator
        and rule in ("local-auto", "local-or-codex")
        and requested not in routes
    ):
        if (
            preferred not in pools.get(rule, [])
            or preferred not in routes
            or preferred.startswith("openai-codex/")
        ):
            raise Unavailable("The chosen model is no longer available for this rule.")
        requested = rule
    else:
        preferred = ""
    if requested not in pools:
        if requested not in routes:
            raise Unavailable("Model is no longer permitted. Choose another model.")
        if not _unlocked(routes[requested]):
            raise Unavailable("Sign in to the selected provider in Connections.")
        return requested
    choices = pools[requested]
    if (
        not isinstance(choices, list)
        or not choices
        or not all(isinstance(name, str) and name for name in choices)
    ):
        raise ValueError("Each model pool needs at least one model ID")
    cloud = choices[-1] if choices[-1].startswith("openai-codex/") else None
    local = choices[:-1] if cloud else choices
    if (
        not local
        or any(name.startswith("openai-codex/") for name in local)
        or (cloud and requested != "local-or-codex")
    ):
        raise ValueError("Only Local Or Codex may use a final Codex fallback")
    if preferred:
        local = [preferred, *(k for k in local if k != preferred)]
    local = [k for k in local if k in routes and _unlocked(routes[k])]
    config = _load(root)
    with ThreadPoolExecutor(max_workers=min(12, max(1, len(local)))) as workers:
        ready = list(workers.map(lambda name: _available(name, config), local))
    for name, online in zip(local, ready):
        if online:
            return name
    if cloud and cloud in routes and _unlocked(routes[cloud]):
        return cloud
    raise Unavailable(
        f"No permitted model available for {requested}. Check hosts and sign-in."
    )


def status(chat: str = "", *, probe: bool = True) -> dict:
    """Purpose: Report the active profile's eligible routes and live availability.
    Input: The caller's profile context. Never return URLs or credentials.
    Output: The policy revision, mode membership and exact local model health.
    """
    from hermes_cli.config import load_config

    from . import profile
    from .transport import pool

    cfg = profile()
    profile_config = load_config()
    settings = profile_config.get("bladerunner", {})
    config = _load(cfg.root)
    data = policy.read(cfg.root, required=cfg.managed)
    peer = pool().get(cfg)
    entries = policy.catalog(peer)
    routes = _routes(cfg.root, entries, required=cfg.managed)
    modes = rules(settings, config, routes, data)
    prefs = (data or {}).get("preferences", {})
    local = set(prefs.get("local", []))
    local.update(key for key in routes if is_local(config, key))
    if not prefs:
        local.update(modes.get("local-auto", []))
    journal = Journal(cfg.root, chat) if (cfg.root / "turns.sqlite").exists() else None
    efforts = effort_choices(routes, data, journal)
    details = {
        "modes": {k: [m for m in v if m in routes] for k, v in modes.items()},
        "default": default_model(config, data, peer),
        "reasoning": efforts,
        "override": journal.effort() if chat and journal else None,
    }
    # The closed composer must never wake a socket-activated model server.
    if not probe:
        return details
    states = {}
    for key, meta in routes.items():
        if not _unlocked(meta):
            states[key] = "Sign in required"
        elif key.startswith("openai-codex/"):
            states[key] = "Signed in · access unverified"
        elif key in local:
            states[key] = "Available" if _available(key, config) else "Offline"
        else:
            states[key] = "Access unverified"
    last = None
    if chat and journal:
        row = journal.latest()
        if row and row["stage"] == "recorded":
            last = json.loads(row["binding"]).get("model")
    return {
        **details,
        "local": sorted(local),
        "last": last,
        "agent": cfg.name,
        "models": states,
        # This read-only list never feeds selection, a probe or the ACP allowlist.
        "disconnected": {
            key: wire if key.startswith("local/") else None
            for key, wire in (data["models"] if data else {}).items()
            if key not in states
        },
        "policy": data["revision"] if data else None,
        "received": data["received"] if data else None,
    }


def clear_changed_effort(chat: str, requested: str) -> None:
    """Keep the override across rule changes for the same preferred model."""
    from . import profile

    cfg = profile()
    if not chat or not (cfg.root / "turns.sqlite").exists():
        return
    journal = Journal(cfg.root, chat)
    override = journal.effort()
    if not override:
        return
    modes = status(probe=False)["modes"]
    if override["model"] != preferred_model(requested, modes):
        journal.set_effort("", "")


def set_effort(chat: str, model: str, effort: str) -> dict:
    """Purpose: Store a validated choice for exactly one profile and chat.
    Input: The stored chat ID, the concrete model and a level or empty reset.
    Output: The saved override. A reset removes it.
    """
    from . import profile

    if not chat.strip() or len(chat) > 512:
        raise ValueError("Choose a chat first")
    _validate_effort(model, effort)
    journal = Journal(profile().root, chat)
    journal.set_effort(model, effort)
    return {"override": journal.effort()}


def set_agent_effort(model: str, effort: str) -> dict:
    """Store a model preference in this agent's local profile only."""
    from . import profile

    _validate_effort(model, effort)
    journal = Journal(profile().root, "")
    journal.set_agent_effort(model, effort)
    return {"agentDefault": effort or None}


def _validate_effort(model: str, effort: str) -> None:
    if not model.strip():
        raise ValueError("Choose a model first")
    if effort:
        choices = status(probe=False)["reasoning"].get(model, {})
        if effort not in choices.get("levels", []):
            raise ValueError("This model does not offer that reasoning level")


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
