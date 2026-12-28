"""Purpose: Test passkey account and challenge boundaries in the built gateway.
Input: A local account and synthetic requests. No Apple account is necessary.
Output: Test failures if another session can use an enrollment request.
"""

import secrets
import unittest
from dataclasses import replace
from types import SimpleNamespace
from unittest.mock import patch

from fastapi import HTTPException
from fastapi.responses import JSONResponse
from hermes_cli.dashboard_auth import passkeys
from plugins.dashboard_auth.basic import (
    BasicAuthProvider,
    InvalidCredentialsError,
    hash_password,
)


class PasskeyTests(unittest.TestCase):
    """Purpose: Verify that sign-in and registration use distinct credentials.
    Input: A fresh secret and password hash for each test.
    Output: Session and challenge assertions.
    """

    def setUp(self) -> None:
        self.settings = {
            "username": "owner",
            "password_hash": hash_password(secrets.token_urlsafe()),
            "secret": secrets.token_bytes(32),
        }
        self.owner = BasicAuthProvider(**self.settings)
        self.domain = "bladerunner.test"
        self.handle = self.owner.passkey_handle(self.domain)
        self.session = self.owner.passkey_session(self.domain, self.handle)
        self.request = SimpleNamespace(
            app=SimpleNamespace(state=SimpleNamespace()), cookies={}
        )

    def test_restart_and_account_rotation(self) -> None:
        restarted = BasicAuthProvider(**self.settings)
        self.assertEqual(restarted.passkey_handle(self.domain), self.handle)
        self.assertEqual(self.session.provider, "basic")
        self.assertEqual(self.session.user_id, "owner")
        with self.assertRaises(InvalidCredentialsError):
            restarted.passkey_session("other.test", self.handle)
        for change in (
            {"username": "other"},
            {"password_hash": hash_password(secrets.token_urlsafe())},
            {"secret": secrets.token_bytes(32)},
        ):
            updated = BasicAuthProvider(**(self.settings | change))
            with self.assertRaises(InvalidCredentialsError):
                updated.passkey_session(self.domain, self.handle)

    def test_password_session_binding(self) -> None:
        self._offer()
        other = replace(self.session, access_token=secrets.token_urlsafe())
        with self.assertRaises(HTTPException) as failed:
            passkeys._consume(self.request, other)
        self.assertEqual(failed.exception.status_code, 400)
        with self.assertRaises(HTTPException):
            passkeys._consume(self.request, self.session)

    def test_expired_enrollment(self) -> None:
        with patch.object(passkeys.time, "monotonic", return_value=1):
            self._offer()
        with (
            patch.object(
                passkeys.time, "monotonic", return_value=1 + passkeys.TTL_SECONDS
            ),
            self.assertRaises(HTTPException),
        ):
            passkeys._consume(self.request, self.session)

    def test_distinct_challenge_types(self) -> None:
        self._offer()
        with self.assertRaises(HTTPException):
            passkeys._consume(self.request)
        self.assertEqual(passkeys._consume(self.request, self.session), {"test": 1})
        with self.assertRaises(HTTPException):
            passkeys._consume(self.request, self.session)

    def _offer(self) -> None:
        response = JSONResponse({})
        passkeys._remember(self.request, response, {"test": 1}, self.session)
        cookie = response.headers["set-cookie"]
        self.assertTrue(cookie.startswith("__Host-"))
        for attribute in ("Secure", "HttpOnly", "SameSite=strict", "Path=/"):
            self.assertIn(attribute, cookie)
        name, value = cookie.split(";", 1)[0].split("=", 1)
        self.request.cookies[name] = value
