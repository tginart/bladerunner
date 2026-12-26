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

LOGGER = logging.getLogger(__name__)


class Unavailable(Exception):
    """No model in the requested pool currently serves its configured ID."""


def model_options(current: str) -> dict:
    """Purpose: Keep the browser picker on the ACP provider across model changes.
    Input: The current chat's model ID.
    Output: The same inventory shape as the native Hermes model picker.
    """
    from hermes_cli.config import load_config

    config = load_config()
    settings = config.get("bladerunner", {})
    default = config["model"]["default"]
    models = [default, *settings.get("models", []), *settings.get("model_pools", {})]
    return {
        "model": current,
        "provider": "bladerunner",
        "providers": [
            {
                "slug": "bladerunner",
                "name": "Bladerunner",
                "is_current": True,
                "authenticated": True,
                "is_user_defined": False,
                "models": list(dict.fromkeys(models)),
            }
        ],
    }


def select_model(root: Path, requested: str, pools: dict) -> str:
    """Purpose: Probe configured local endpoints in parallel, then honor priority.
    Input: The child home, a model or pool name, and ordered model IDs per pool.
    Output: A concrete model. Only an explicit last Codex entry permits cloud use.
    """
    if requested not in pools:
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
    if not local or any(name.startswith("openai-codex/") for name in local):
        raise ValueError("Use local models first and at most one Codex fallback")
    with (root / "config.toml").open("rb") as stream:
        config = tomllib.load(stream)
    with ThreadPoolExecutor(max_workers=len(local)) as workers:
        checks = [workers.submit(_available, name, config) for name in local]
        ready = [check.result() for check in checks]
    for name, online in zip(local, ready):
        if online:
            return name
    if cloud:
        return cloud
    raise Unavailable(
        f"No local model available for {requested}. Try again or choose Codex."
    )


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
