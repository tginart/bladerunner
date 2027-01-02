"""Purpose: Share the active agent's Bladerunner sign-in with the dashboard.
Input: A scoped profile and a pending OAuth session.
Output: Public device flow fields only. The CLI owns all credential writes.
"""

import os
import re
import subprocess
import threading
import time
from typing import Any

from . import policy, profile
from .routing import _routes
from .transport import pool


def codex_status() -> dict:
    """Read the same credential locks that Bladerunner exposes to its picker."""
    cfg = profile()
    models = _routes(cfg.root, policy.catalog(pool().get(cfg)), required=cfg.managed)
    return {
        "logged_in": any(
            name.startswith("openai-codex/")
            and not meta.get("requiresOAuth")
            and not meta.get("requiresApiKey")
            for name, meta in models.items()
        ),
        "source": "bladerunner",
        "source_label": "Bladerunner",
    }


def logout() -> None:
    cfg = profile()
    subprocess.run(
        [cfg.binary, "logout", "--openai"],
        env=_env(cfg),
        stdin=subprocess.DEVNULL,
        capture_output=True,
        check=True,
        timeout=20,
    )


def login(cfg: Any, session: dict, lock: threading.Lock) -> None:
    """Purpose: Run the exact same device flow as terminal sign-in.
    Input: The profile captured on login, a session and the session lock.
    Output: A one-use code and the final CLI outcome. Do not log child output.
    """
    with subprocess.Popen(
        [cfg.binary, "login", "--openai", "--device-auth"],
        env=_env(cfg),
        text=True,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    ) as proc:

        def stop() -> None:
            if proc.poll() is None:
                proc.terminate()

        timer = threading.Timer(900, stop)
        timer.start()
        try:
            with lock:
                if session.get("cancelled"):
                    stop()
                    return
                session["_bladerunner_process"] = proc
            for line in proc.stderr:
                code = line.strip()
                if not re.fullmatch(r"[A-Z0-9]{4}-[A-Z0-9]{4,5}", code):
                    continue
                with lock:
                    session.update(
                        user_code=code,
                        verification_url="https://auth.openai.com/codex/device",
                        expires_in=900,
                        expires_at=time.time() + 900,
                        interval=3,
                    )
            result = proc.wait()
            with lock:
                if session.get("cancelled"):
                    return
                if result:
                    session.update(
                        status="error",
                        error_message="Bladerunner sign-in failed or expired. Try again.",
                    )
                else:
                    session["status"] = "approved"
        finally:
            timer.cancel()
            with lock:
                session.pop("_bladerunner_process", None)
            stop()


def _env(cfg: Any) -> dict:
    return {
        **{
            k: os.environ[k]
            for k in ("PATH", "LANG", "TMPDIR", "TERM")
            if k in os.environ
        },
        "HOME": str(cfg.root),
        "BLADERUNNER_HOME": str(cfg.root),
    }
