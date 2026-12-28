"""Purpose: Add WebAuthn to the owner's HTTPS dashboard.
Input: The configured site, the active password account and a browser ceremony.
Output: A public credential or a standard gateway session.
"""

import hashlib
import html
import logging
import secrets
import sqlite3
import struct
import time
from collections import OrderedDict
from dataclasses import dataclass
from pathlib import Path
from urllib.parse import urlsplit

from fastapi import APIRouter, HTTPException, Request
from fastapi.responses import HTMLResponse, JSONResponse, RedirectResponse, Response
from fido2.server import Fido2Server, reject_cross_origin
from fido2.webauthn import (
    AuthenticationResponse,
    AuthenticatorAttachment,
    PublicKeyCredentialRpEntity,
    PublicKeyCredentialUserEntity,
    RegistrationResponse,
    ResidentKeyRequirement,
    UserVerificationRequirement,
)
from hermes_cli import webapp_sign_in
from hermes_cli.dashboard_auth import get_provider, routes
from hermes_cli.dashboard_auth.base import Session
from hermes_cli.dashboard_auth.cookies import detect_https
from hermes_cli.dashboard_auth.middleware import peek_session
from hermes_cli.dashboard_auth.registry import list_interactive_entries
from hermes_cli.dashboard_auth.request_utils import client_ip
from pydantic import BaseModel

from .store import Credentials

router = APIRouter()
LOG = logging.getLogger(__name__)
TTL_SECONDS = 300
MAX_PENDING = 256
REQUIRED = UserVerificationRequirement.REQUIRED
INVALID = (ValueError, TypeError, KeyError, IndexError, OverflowError, struct.error)
TEMPLATE = Path(__file__).with_name("login.html")


@dataclass(frozen=True)
class Challenge:
    """Keep a one-use WebAuthn state on this gateway for one browser."""

    state: dict
    expires: float
    token_digest: bytes | None


class Reply(BaseModel):
    credential: dict
    next: str = ""


def enabled(request: Request) -> bool:
    """Purpose: Restrict the new page to the single-owner HTTPS web app.
    Input: A gateway request with its trusted listener configuration.
    Output: False for local launch links, native brokers and other providers.
    """
    state = request.app.state
    site = urlsplit(getattr(state, "listener_public_url", "") or "")
    return (
        webapp_sign_in.applies(request)
        and not routes.private_launch(state)
        and site.scheme == "https"
        and bool(site.hostname)
        and not site.username
        and not site.password
        and site.path in ("", "/")
        and not site.query
        and not site.fragment
        and not routes._prefix(request)
        and not routes._has_active_native_broker(request)
        and [name for name, _ in list_interactive_entries()] == ["basic"]
        and hasattr(get_provider("basic"), "passkey_handle")
    )


def page(request: Request, next_path: str) -> Response:
    """Purpose: Prefer an existing login, then a passkey, then a password.
    Input: A validated same-origin destination.
    Output: A redirect or a private page without credentials.
    """
    setup = request.query_params.get("setup") == "1"
    if not setup and peek_session(request) is not None:
        return RedirectResponse(
            next_path or "/", status_code=303, headers=routes._NO_STORE
        )
    try:
        enrolled = bool(_store(request).list_keys())
    except (OSError, sqlite3.Error, *INVALID):
        LOG.exception("Unable to read passkeys. Password login remains available.")
        enrolled = False
    nonce = secrets.token_urlsafe(24)
    headers = {
        **routes._NO_STORE,
        "X-Frame-Options": "DENY",
        "Content-Security-Policy": (
            "default-src 'none'; frame-ancestors 'none'; base-uri 'none'; "
            "form-action 'self'; connect-src 'self'; img-src 'self'; manifest-src 'self'; "
            f"style-src 'nonce-{nonce}'; script-src 'nonce-{nonce}'"
        ),
    }
    output = TEMPLATE.read_text().replace("{{nonce}}", nonce)
    output = output.replace("{{mode}}", "signin" if enrolled and not setup else "setup")
    return HTMLResponse(
        output.replace("{{next}}", html.escape(next_path, quote=True)), headers=headers
    )


def check_enrollment(request: Request, provider: str) -> None:
    """Allow a new passkey only after a fresh password login on this site."""
    _require_origin(request)
    if provider != "basic":
        raise HTTPException(403, "Use the owner account.")


def offer(request: Request, session: Session, target: str) -> JSONResponse:
    """Purpose: Bind a new credential to this exact password login.
    Input: The owner session immediately after a successful password check.
    Output: Registration options and a short-lived, browser-bound challenge.
    """
    store = _store(request)
    user = PublicKeyCredentialUserEntity(
        id=store.owner, name=session.user_id, display_name=session.user_id
    )
    try:
        options, state = _server(request).register_begin(
            user,
            credentials=store.list_keys(),
            resident_key_requirement=ResidentKeyRequirement.REQUIRED,
            authenticator_attachment=AuthenticatorAttachment.PLATFORM,
            user_verification=REQUIRED,
        )
    except (OSError, sqlite3.Error, *INVALID):
        LOG.exception("Passkey registration unavailable")
        return JSONResponse({"ok": True, "next": target}, headers=routes._NO_STORE)
    response = JSONResponse(
        {"ok": True, "next": target, **dict(options)}, headers=routes._NO_STORE
    )
    _remember(request, response, state, session)
    return response


@router.post("/auth/passkey/register")
async def register(request: Request, body: Reply) -> JSONResponse:
    """Purpose: Store only the public part of a verified platform credential.
    Input: A signed-in browser and the result of credentials.create.
    Output: One new credential. A failed attempt does not revoke the password.
    """
    _require_origin(request)
    session = getattr(request.state, "session", None)
    if not session or session.provider != "basic" or not webapp_sign_in.check(request):
        raise HTTPException(403, "Confirm the owner password first.")
    state = _consume(request, session)
    try:
        reply = RegistrationResponse.from_dict(body.credential)
        auth = _server(request).register_complete(state, reply)
        key = auth.credential_data
        if not key or not key.credential_id or key.credential_id != reply.raw_id:
            raise ValueError("Credential ID mismatch")
        _store(request).add(key, auth.counter)
    except (*INVALID, sqlite3.IntegrityError):
        routes._login_failure(request, "passkey", "invalid_registration")
        raise HTTPException(400, "Passkey registration failed.") from None
    return _success(request, session)


@router.post("/auth/passkey/options")
async def options(request: Request) -> JSONResponse:
    """Use discoverable credentials. Do not expose the owner's credential IDs."""
    _require_origin(request)
    options, state = _server(request).authenticate_begin(user_verification=REQUIRED)
    response = JSONResponse(dict(options), headers=routes._NO_STORE)
    _remember(request, response, state)
    return response


@router.post("/auth/passkey/sign-in")
async def sign_in(request: Request, body: Reply) -> JSONResponse:
    """Purpose: Verify the device response before the gateway issues cookies.
    Input: One fresh assertion and the route to open after sign-in.
    Output: The same session, logout and socket access as a password login.
    """
    _require_origin(request)
    state = _consume(request)
    if routes._password_rate_limited("webauthn:" + client_ip(request)):
        raise HTTPException(429, "Wait before trying again.")
    store = _store(request)
    try:
        reply = AuthenticationResponse.from_dict(body.credential)
        if reply.response.user_handle != store.owner:
            raise ValueError("Different passkey owner")
        key = _server(request).authenticate_complete(state, store.list_keys(), reply)
        store.advance(key, reply.response.authenticator_data.counter)
    except INVALID:
        routes._login_failure(request, "passkey", "invalid_assertion")
        raise HTTPException(401, "Passkey not accepted.") from None
    provider = get_provider("basic")
    session = provider.passkey_session(_domain(request), store.owner)
    target, _ = routes._complete_login(
        request, "passkey", session, broker_state="", next_raw=body.next
    )
    response = _success(request, None, target)
    routes._set_session(response, request, session)
    return response


def _require_origin(request: Request) -> None:
    if (
        not enabled(request)
        or not detect_https(request)
        or request.headers.getlist("origin") != [_origin(request)]
        or request.headers.get("sec-fetch-site", "same-origin") != "same-origin"
    ):
        raise HTTPException(403, "Use the private HTTPS dashboard.")


def _origin(request: Request) -> str:
    return request.app.state.listener_public_url.rstrip("/")


def _domain(request: Request) -> str:
    return urlsplit(_origin(request)).hostname


def _server(request: Request) -> Fido2Server:
    origin = _origin(request)
    return Fido2Server(
        PublicKeyCredentialRpEntity(name="Bladerunner", id=_domain(request)),
        verify_origin=lambda value: value == origin,
        verify_top_origin=reject_cross_origin,
        allowed_algorithms=[-7],
    )


def _store(request: Request) -> Credentials:
    root = Path(request.app.state.webapp_home) / "webapp"
    owner = get_provider("basic").passkey_handle(_domain(request))
    return Credentials(root / "passkeys.sqlite3", owner)


def _cookie(request: Request, session: Session | None) -> str:
    purpose = "register" if session else "login"
    return f"__Host-br-{purpose}-{webapp_sign_in.cookie_gateway(request)}"


def _binding(session: Session | None) -> bytes | None:
    return hashlib.sha256(session.access_token.encode()).digest() if session else None


def _remember(
    request: Request, response: Response, state: dict, session: Session | None = None
) -> None:
    """Purpose: Keep state private and limit anonymous memory use.
    Input: Options from the FIDO2 server and an optional password session.
    Output: A random cookie for one operation. A restart clears all requests.
    """
    app = request.app.state
    if not hasattr(app, "passkey_requests"):
        app.passkey_requests = OrderedDict()
    pending = app.passkey_requests
    now = time.monotonic()
    while pending and (
        len(pending) >= MAX_PENDING or next(iter(pending.values())).expires <= now
    ):
        pending.popitem(last=False)
    nonce = secrets.token_urlsafe(32)
    pending[nonce] = Challenge(state, now + TTL_SECONDS, _binding(session))
    response.set_cookie(
        _cookie(request, session),
        nonce,
        secure=True,
        httponly=True,
        samesite="strict",
        max_age=TTL_SECONDS,
        path="/",
    )


def _consume(request: Request, session: Session | None = None) -> dict:
    nonce = request.cookies.get(_cookie(request, session), "")
    pending = getattr(request.app.state, "passkey_requests", {})
    entry = pending.pop(nonce, None)
    if (
        not entry
        or entry.expires <= time.monotonic()
        or entry.token_digest != _binding(session)
    ):
        raise HTTPException(400, "Sign-in request expired. Start again.")
    return entry.state


def _success(
    request: Request, session: Session | None, target: str = "/"
) -> JSONResponse:
    response = JSONResponse({"ok": True, "next": target}, headers=routes._NO_STORE)
    response.delete_cookie(
        _cookie(request, session), secure=True, httponly=True, samesite="strict"
    )
    return response
