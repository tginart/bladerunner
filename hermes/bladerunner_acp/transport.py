"""Purpose: Multiplex ACP requests over one local agent per profile.
Input: A trusted profile and JSON-RPC messages.
Output: Responses and callbacks scoped to the live connection.
"""

import atexit
import json
import os
import subprocess
import threading
import time
from concurrent.futures import Future, TimeoutError
from functools import cache
from typing import Any

CONTEXT = "x.ai/clientContext"
MAX_LINE = 16 * 1024 * 1024


@cache
def pool() -> "Pool":
    owner = Pool()
    atexit.register(owner.close)
    return owner


class Pool:
    """Purpose: Reuse a process between turns without sharing profiles.
    Input: A local launch configuration.
    Output: An initialized peer. A replaced process loses all its bindings.
    """

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.children = {}

    def get(self, cfg: Any) -> "Peer":
        with self.lock:
            child = self.children.get(cfg.home)
            if child and child.cfg == cfg and child.alive:
                return child
            if child:
                child.close()
            child = Peer(cfg)
            self.children[cfg.home] = child
            return child

    def close(self) -> None:
        for child in self.children.values():
            child.close()


class Peer:
    """Purpose: Keep the sole reader free while the owner waits for an approval.
    Input: A private stdio process and independent session and server IDs.
    Output: One response per request. EOF fails all in-flight requests.
    """

    def __init__(self, cfg: Any) -> None:
        self.cfg = cfg
        self.pending = {}
        self.sessions = {}
        self.servers = {}
        self.sequence = 0
        self.lock = threading.Lock()
        self.writer = threading.Lock()
        self.slots = threading.BoundedSemaphore(8)
        self.alive = True
        env = {
            k: os.environ[k]
            for k in ("PATH", "LANG", "TMPDIR", "TERM")
            if k in os.environ
        }
        env.update(
            HOME=str(cfg.root),
            BLADERUNNER_HOME=str(cfg.root),
            BLADERUNNER_SYSTEM_PROMPT_LABEL=cfg.name,
        )
        self.proc = subprocess.Popen(
            [cfg.binary, *cfg.args],
            cwd=cfg.workspace,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        )
        threading.Thread(target=self._read, daemon=True).start()
        try:
            result = self.rpc(
                "initialize",
                {
                    "protocolVersion": 1,
                    "clientCapabilities": {},
                    "clientInfo": {"name": "hermes", "version": "1"},
                },
            )
            caps = result.get("agentCapabilities", {})
            meta = result.get("_meta", {})
            policy = meta.get(CONTEXT, {})
            if not (
                result.get("protocolVersion") == 1
                and caps.get("loadSession")
                and meta.get("x.ai/mcp/sdk") is True
                and policy.get("version") == 1
                and policy.get("turnContext") is True
            ):
                raise RuntimeError(
                    "Bladerunner lacks the required client context or MCP capabilities"
                )
            self.resume = "resume" in caps.get("sessionCapabilities", {})
        except BaseException:
            self.close()
            raise

    def send(self, body: dict) -> None:
        line = json.dumps({"jsonrpc": "2.0", **body}, ensure_ascii=False).encode()
        if len(line) > MAX_LINE:
            raise ValueError("ACP message exceeds 16 MiB")
        with self.writer:
            self.proc.stdin.write(line + b"\n")
            self.proc.stdin.flush()

    def rpc(
        self, method: str, params: dict, timeout_s: float = 60, *, turn: Any = None
    ) -> dict:
        """Purpose: Correlate a request and keep cancellation bounded.
        Input: One ACP method, its payload and an optional live turn.
        Output: The terminal response. Timeouts never start another prompt.
        """
        future = Future()
        with self.lock:
            if not self.alive:
                raise ConnectionError("Bladerunner stopped")
            self.sequence += 1
            key = self.sequence
            self.pending[key] = future
        try:
            self.send({"id": key, "method": method, "params": params})
            deadline = time.monotonic() + timeout_s
            while not future.done():
                if turn:
                    if turn.cancelled.is_set() or time.monotonic() >= deadline:
                        turn.cancel()
                        deadline = min(deadline + 15, turn.cancel_at + 15)
                    turn.drain()
                if time.monotonic() > deadline:
                    self.close()
                    raise TimeoutError(f"Bladerunner {method} timed out")
                try:
                    future.result(timeout=0.1)
                except TimeoutError:
                    continue
            if turn:
                turn.drain()
            reply = future.result()
            if "error" in reply:
                err = reply["error"]
                raise RuntimeError(
                    f"{method}: {err.get('message')} {str(err.get('data', ''))[:500]}"
                )
            return reply["result"]
        finally:
            with self.lock:
                self.pending.pop(key, None)

    def close(self) -> None:
        self.alive = False
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        self.proc.stdin.close()

    def _read(self) -> None:
        """Purpose: Route messages until the child stops.
        Input: One bounded JSON document per line.
        Output: A response, an event, or a reverse request for a bound owner.
        """
        try:
            with self.proc.stdout as stream:
                while line := stream.readline(MAX_LINE + 1):
                    if len(line) > MAX_LINE:
                        raise ValueError("Oversize ACP response")
                    msg = json.loads(line)
                    if "method" not in msg:
                        with self.lock:
                            future = self.pending.get(msg.get("id"))
                            if future and not future.done():
                                future.set_result(msg)
                        continue
                    params = msg.get("params", {})
                    method = msg["method"]
                    if method.startswith("_") and "params" in params:
                        params = params["params"]
                    if method == "_x.ai/mcp/sdk_call":
                        route = self.servers.get(params.get("serverId"))
                    else:
                        route = self.sessions.get(params.get("sessionId"))
                    if "id" in msg:
                        self._reverse(route, msg["id"], method, params)
                    elif route:
                        route.events.put((method, params))
        except (ValueError, OSError, TypeError, KeyError):
            self.proc.terminate()
        finally:
            with self.lock:
                self.alive = False
                for future in self.pending.values():
                    if not future.done():
                        future.set_exception(
                            ConnectionError("Bladerunner disconnected")
                        )

    def _reverse(self, route: Any, key: Any, method: str, params: dict) -> None:
        """Purpose: Isolate tool calls from the reader and retain Hermes authority.
        Input: The binding captured when the message arrived.
        Output: A JSON-RPC response to this child only.
        """
        if not route or not self.slots.acquire(blocking=False):
            self.send(
                {"id": key, "error": {"code": -32601, "message": "No active binding"}}
            )
            return

        def worker() -> None:
            try:
                value = route.context.copy().run(route.reverse, method, params)
                reply = {"result": value}
            except Exception as exc:  # noqa: BLE001 - Hide private tool errors from the child.
                reply = {"error": {"code": -32603, "message": type(exc).__name__}}
            finally:
                self.slots.release()
            if self.alive:
                self.send({"id": key, **reply})

        threading.Thread(target=worker, daemon=True).start()
