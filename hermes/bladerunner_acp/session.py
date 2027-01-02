"""Purpose: Drive one complete ACP turn at a time for a Hermes conversation.
Input: The authorized Hermes agent, journal and current turn state.
Output: Public answer text, tool progress and a terminal stop reason.
"""

import contextvars
import queue
import threading
import time
import uuid
from typing import Any

from . import services
from .transport import CONTEXT, Peer


class Session:
    """Purpose: Bind a single chat to an agent and its opaque MCP server.
    Input: A profile peer and an optional saved session ID.
    Output: A verified handle with an explicit close and interrupt path.
    """

    def __init__(self, peer: Peer, fingerprint: str) -> None:
        self.peer = peer
        self.fingerprint = fingerprint
        self.sid = None
        self.server = uuid.uuid4().hex
        self.current = None
        self.discovered = threading.Event()

    def attach(self, turn: "Turn", rules: str, sid: str | None, replay: bool) -> None:
        """Purpose: Require a complete policy handshake before dispatch.
        Input: A new or saved ID and the stable client rules.
        Output: A bound session with the exact requested model.
        """
        self.current = turn
        self.peer.servers[self.server] = turn
        if self.sid:
            self.peer.sessions[self.sid] = turn
            return
        cfg = self.peer.cfg
        meta = {
            "agentProfile": {
                "name": cfg.name,
                "description": "Bladerunner personal agent",
                "discoverSkills": False,
            },
            "x.ai/restore_code": False,
            "rules": rules,
            "yoloMode": cfg.mode == "always-approve",
            "autoMode": cfg.mode == "auto",
            "x.ai/mcp/servers": [{"name": "hermes", "serverId": self.server}],
        }
        params = {"cwd": str(cfg.workspace), "mcpServers": [], "_meta": meta}
        method = "session/new"
        if sid:
            self.peer.sessions[sid] = turn
            params["sessionId"] = sid
            method = (
                "session/load" if replay or not self.peer.resume else "session/resume"
            )
        info = self.peer.rpc(method, params)
        self.sid = sid or info["sessionId"]
        self.peer.sessions[self.sid] = turn
        policy = info.get("_meta", {}).get(CONTEXT)
        if policy != {
            "version": 1,
            "memory": False,
            "scheduler": False,
            "skillDiscovery": False,
            "permissionMode": cfg.mode,
        }:
            raise RuntimeError(
                "Bladerunner refused the profile context or permission mode"
            )
        self.model_options = info.get("configOptions", [])
        if not self.discovered.wait(15):
            raise RuntimeError("Hermes MCP discovery did not complete")

    def select(self, model: str, *, effort: str | None = None) -> None:
        self._select_option("model", model)
        if effort:
            self._select_option("reasoning_effort", effort)

    def _select_option(self, key: str, value: str) -> None:
        """Purpose: Confirm each ACP option before prompt dispatch.
        Input: A model or its reasoning effort.
        Output: Current options, including changes due to a model switch.
        """

        def current() -> str | None:
            return next(
                (o.get("currentValue") for o in self.model_options if o["id"] == key),
                None,
            )

        if current() == value:
            return
        reply = self.peer.rpc(
            "session/set_config_option",
            {"sessionId": self.sid, "configId": key, "value": value},
        )
        self.model_options = reply["configOptions"]
        if current() != value:
            raise ValueError(f"Bladerunner could not select {key} {value}")

    def request_interrupt(self) -> None:
        if self.current:
            self.current.cancel()

    def release(self) -> None:
        self.peer.servers.pop(self.server, None)
        self.peer.sessions.pop(self.sid, None)
        self.current = None

    def close(self) -> None:
        try:
            self.request_interrupt()
        finally:
            self.release()
        if self.sid and self.peer.alive:
            self.peer.rpc("session/close", {"sessionId": self.sid}, timeout_s=10)
        self.sid = None


class Turn:
    """Purpose: Project public events and fence reverse operations.
    Input: One active session and its new or replayed prompt ID.
    Output: Public content only. Private reasoning never enters Hermes.
    """

    def __init__(self, session: Session, agent: Any, state: Any, journal: Any) -> None:
        self.session = session
        self.cfg = session.peer.cfg
        self.agent = agent
        self.state = state
        self.journal = journal
        self.context = contextvars.copy_context()
        self.discovered = session.discovered
        self.events = queue.SimpleQueue()
        self.active = False
        self.cancelled = threading.Event()
        self.cancel_at = 0.0
        self.cards = set()
        self.approved_handoffs = set()
        self.completed_tools = set()
        self.final_text = ""
        self.projected_messages = []
        self.tool_iterations = 0
        self.interrupted = False
        self.error = None
        self.stop = None
        self.usage = {}

    def prompt(self, blocks: list, references: list[str]) -> None:
        self.active = True
        try:
            result = self.session.peer.rpc(
                "session/prompt",
                {
                    "sessionId": self.session.sid,
                    "prompt": blocks,
                    "_meta": {
                        "promptId": self.journal.prompt,
                        "x.ai/turnContext": references,
                    },
                },
                timeout_s=3600,
                turn=self,
            )
            meta = result.get("_meta") or {}
            if meta.get("promptId", self.journal.prompt) != self.journal.prompt:
                raise RuntimeError("ACP returned another prompt ID")
            usage = result.get("usage") or meta.get("usage") or meta
            self.finish(
                result["stopReason"],
                {
                    key: value
                    for key, value in usage.items()
                    if key
                    in (
                        "inputTokens",
                        "outputTokens",
                        "cachedReadTokens",
                        "reasoningTokens",
                    )
                    and isinstance(value, int)
                    and value >= 0
                },
            )
        finally:
            self.active = False
            self.withdraw()

    def finish(self, stop: str, usage: dict) -> None:
        self.stop = stop
        self.usage = usage
        self.interrupted = stop in ("cancelled", "canceled")
        if not self.interrupted and stop != "end_turn":
            self.error = f"Bladerunner stopped with {stop}"
        if self.final_text:
            self.projected_messages.append(
                {"role": "assistant", "content": self.final_text}
            )

    def reverse(self, method: str, params: dict) -> dict:
        if self.session.current is not self:
            raise PermissionError("Stale binding")
        if method == "_x.ai/mcp/sdk_call":
            return services.mcp(self, params["message"])
        if method == "session/request_permission" and self.active:
            pid = params.get("_meta", {}).get("promptId")
            if pid in (None, self.journal.prompt):
                return services.decide(self, params)
        raise PermissionError("Unknown or expired request")

    def withdraw(self) -> None:
        if self.cards:
            from approval import gate

            for key, request in tuple(self.cards):
                gate.withdraw_gateway_approval(key, request, "interrupted")
                self.cards.discard((key, request))

    def cancel(self) -> None:
        if self.cancelled.is_set():
            return
        self.cancel_at = time.monotonic()
        self.cancelled.set()
        self.withdraw()
        if self.active:
            self.session.peer.send(
                {"method": "session/cancel", "params": {"sessionId": self.session.sid}}
            )

    def drain(self, replay: str | None = None) -> None:
        """Purpose: Collect a final segment and discard replay from other turns.
        Input: Ordered notifications and the optional outstanding prompt ID.
        Output: Only a matching terminal event settles an interrupted request.
        """
        while not self.events.empty():
            _method, params = self.events.get_nowait()
            update = params.get("update", {})
            kind = update.get("sessionUpdate") or update.get("type")
            meta = params.get("_meta", {}) or update.get("_meta", {})
            pid = update.get("prompt_id") or meta.get("promptId")
            if pid and pid != (replay or self.journal.prompt):
                continue
            if replay and pid != replay:
                continue
            if kind == "turn_completed" and replay:
                self.finish(update["stop_reason"], update.get("usage") or {})
            elif kind == "agent_message_chunk":
                text = update.get("content", {}).get("text", "")
                self.final_text += text
                if not replay and not getattr(self.agent, "_hold_stream", False):
                    self.agent._fire_stream_delta(text)
            elif kind in ("tool_call", "tool_call_update"):
                ident = update["toolCallId"]
                done = update.get("status") in ("completed", "failed")
                if ident in self.completed_tools or (kind != "tool_call" and not done):
                    continue
                self.final_text = ""
                if done:
                    self.completed_tools.add(ident)
                    self.tool_iterations += 1
                callback = getattr(self.agent, "tool_progress_callback", None)
                if callback and not replay:
                    callback(
                        "tool.completed" if done else "tool.started",
                        update.get("kind", "tool"),
                        None,
                        {},
                    )
