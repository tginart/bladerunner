"""Purpose: Run local duties for one active gateway profile.
Input: Explicit watch commands and the profile inbox.
Output: A bounded durable queue and one isolated consumer per profile.
"""

import asyncio
import logging
import os
import signal
import sys
import tempfile
import time
import uuid
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path
from typing import Any

from .migration import write_json

LOGGER = logging.getLogger(__name__)


@asynccontextmanager
async def profile_services() -> AsyncIterator[None]:
    """Purpose: Supervise only the duties the local owner has enabled.
    Input: A running Hermes gateway and a validated profile.
    Output: A consumer and at most eight watch processes until gateway exit.
    """
    from hermes_cli.config import load_config

    from . import profile

    settings = load_config()
    config = settings.get("bladerunner") or {}
    if not config or settings.get("model", {}).get("provider") != "bladerunner":
        yield
        return
    cfg = profile()
    watches = config.get("watches", [])
    if not watches and not config.get("chief"):
        yield
        return
    if len(watches) > 8 or any(not valid_watch(argv) for argv in watches):
        raise ValueError(
            "Specify up to eight watch argument lists with absolute executables"
        )
    async with asyncio.TaskGroup() as tasks:
        children = [tasks.create_task(consume(cfg.home))]
        for argv in watches:
            children.append(tasks.create_task(watch(cfg, argv)))
        try:
            yield
        finally:
            for task in children:
                task.cancel()


def valid_watch(argv: Any) -> bool:
    return (
        isinstance(argv, list)
        and bool(argv)
        and all(isinstance(arg, str) and arg for arg in argv)
        and Path(argv[0]).is_absolute()
        and os.access(argv[0], os.X_OK)
    )


async def consume(home: Path) -> None:
    """Purpose: Keep profile globals and assignment credentials in a separate process.
    Input: A bounded queue. A crashed consumer leaves claimed items for review.
    Output: A completion receipt or a visible gateway error.
    """
    bootstrap = Path(__file__).resolve().parents[2] / "bootstrap.py"
    while True:
        if any((home / "inbox").glob("*.json")):
            child = await asyncio.create_subprocess_exec(
                sys.executable,
                "-I",
                "-B",
                str(bootstrap),
                "migration",
                "receive",
                str(home),
                stdin=asyncio.subprocess.DEVNULL,
                start_new_session=True,
            )
            try:
                if await child.wait():
                    LOGGER.error(
                        "Profile inbox stopped. Check claimed work before retry."
                    )
            finally:
                await stop(child)
        await asyncio.sleep(5)


async def watch(cfg: Any, argv: list[str]) -> None:
    """Purpose: Read a local stream without a shell or inherited gateway credentials.
    Input: An owner-specified argument list. The legacy export grants no permission.
    Output: At most ten untrusted lines per minute and a log of gaps or restarts.
    """
    inbox = cfg.home / "inbox"
    inbox.mkdir(mode=0o700, exist_ok=True)
    start, count = time.monotonic(), 0
    while True:
        child = await asyncio.create_subprocess_exec(
            *argv,
            cwd=cfg.workspace,
            env={"HOME": str(cfg.root), "PATH": "/usr/bin:/bin"},
            stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE,
            start_new_session=True,
            limit=8192,
        )
        try:
            while line := await child.stdout.readline():
                if time.monotonic() - start > 60:
                    start, count = time.monotonic(), 0
                count += 1
                if count > 10 or len(list(inbox.glob("*.json"))) >= 32:
                    if count <= 11:
                        LOGGER.warning(
                            "Watch queue or burst limit reached. Dropped event."
                        )
                    continue
                write_json(
                    inbox / f"{uuid.uuid4().hex}.json",
                    {"watch": argv, "event": line.decode(errors="replace")},
                )
        except ValueError:
            LOGGER.warning("Watch line exceeds 8 KiB. Dropped event.")
        finally:
            await stop(child)
        LOGGER.warning("Watch exited. Restart in 30 seconds. Events may be missing.")
        await asyncio.sleep(30)


async def stop(child: asyncio.subprocess.Process) -> None:
    if child.returncode is not None:
        return
    try:
        os.killpg(child.pid, signal.SIGTERM)
        await asyncio.wait_for(child.wait(), timeout=3)
    except ProcessLookupError:
        await child.wait()
    except TimeoutError:
        os.killpg(child.pid, signal.SIGKILL)
        await child.wait()


def update_briefing(job_id: str, text: str) -> None:
    """Purpose: Save a short status for the designated Chief job only.
    Input: A completed cron response and the imported job ID.
    Output: A private atomic replacement of BRIEFING.md.
    """
    from hermes_constants import get_hermes_home

    home = Path(get_hermes_home())
    marker = home / "briefing_job"
    if not marker.exists() or marker.read_text().strip() != job_id:
        return
    with tempfile.NamedTemporaryFile(dir=home, mode="w", delete=False) as stream:
        stream.write("\n".join(text.splitlines()[:3])[:1500] + "\n")
    os.replace(stream.name, home / "BRIEFING.md")
