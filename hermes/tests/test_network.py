"""Purpose: Exercise hosted paths without credentials or a public network.
Input: The packaged interpreter and a temporary legacy profile.
Output: Tests for worker policy, delayed tasks, account refresh and messaging.
"""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from importlib.util import find_spec
from pathlib import Path
from unittest.mock import patch

import bladerunner_network

PORTAL = "https://portal.nousresearch.com"
ASSETS = "https://hermes-assets.nousresearch.com"


class NetworkTests(unittest.TestCase):
    """Purpose: Test the package with old service settings and credentials.
    Input: A disposable profile with auto updates and guest access enabled.
    Output: A failure if Hermes attempts a network request, even if it catches it.
    """

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        env = patch.dict(
            os.environ,
            HOME=tmp.name,
            HERMES_HOME=tmp.name,
            NOUS_PORTAL_BASE_URL=PORTAL,
            TOOL_GATEWAY_USER_TOKEN="fixture-only",
            TELEGRAM_ONBOARDING_URL=PORTAL,
            GATEWAY_RELAY_URL="wss://agents.nousresearch.com/relay",
            GATEWAY_RELAY_SLEEP_URL=PORTAL + "/sleep",
        )
        env.start()
        self.addCleanup(env.stop)
        self.state = {
            "access_token": "fixture-only",
            "refresh_token": "expired",
            "portal_base_url": PORTAL,
        }
        (self.home / "auth.json").write_text(
            json.dumps({"providers": {"nous": self.state}})
        )
        (self.home / "config.yaml").write_text(
            "nous: {guest: true}\n"
            "cron:\n  provider: chronos\n"
            f"  chronos: {{portal_url: {PORTAL}, callback_url: {PORTAL}/fire}}\n"
            "plugins: {auto_apply: true, auto_update_check_hours: 1}\n"
            "model_catalog:\n"
            "  enabled: true\n"
            f"  url: {ASSETS}/api/model-catalog.json\n"
            f"  providers: {{nous: {{url: {PORTAL}/models}}}}\n"
        )

    def test_worker_rejects_host_before_resolution(self) -> None:
        # Emit audit events directly so a regression cannot contact a real host.
        subprocess.run(
            [
                sys.executable,
                "-I",
                "-B",
                "-c",
                """
import sys
for event, args in [
    ("socket.getaddrinfo", (b"API.NoUsResearch.com.", 443, 0, 0, 0)),
    ("socket.connect", (None, ("hermesagent.com", 443))),
    ("urllib.Request", ("https://nousresearch.github.io/doc", None, {}, "GET")),
]:
    try:
        sys.audit(event, *args)
    except PermissionError:
        continue
    raise AssertionError(event)
""",
            ],
            check=True,
        )
        for host in ("127.0.0.1", "api.telegram.org", "notnousresearch.com"):
            self.assertFalse(bladerunner_network.is_hosted(host))

    def test_refresh_and_gateway_tick(self) -> None:
        from hermes_cli import model_catalog, models, plugin_catalog, plugins_cadence
        from hermes_cli.local_runtime import catalog
        from hermes_cli.source_check import check_for_updates
        from tools import skill_revocation, skills_hub_search

        with patch.object(
            bladerunner_network, "_check", side_effect=PermissionError
        ) as check:
            self.assertFalse(check_for_updates(force=True)["supported"])
            self.assertFalse(catalog.refresh_catalog(force=True))
            self.assertFalse(model_catalog.get_catalog(force_refresh=True))
            self.assertIsNone(model_catalog._fetch_provider_override("nous"))
            self.assertFalse(models.fetch_nous_recommended_models(force_refresh=True))
            self.assertIsNone(plugin_catalog.fetch_live_catalog(force=True))
            self.assertIsNone(skills_hub_search._load_hermes_index())
            self.assertFalse(plugins_cadence.check_due(interval_hours=1))
            plugins_cadence.maybe_run_gateway_check(
                run_checks_fn=self.fail, plugins_dir=self.home, now=10**10
            )
            skill_revocation.refresh(max_age=0)
            skill_revocation.refresh_in_background(self.home)
            check.assert_not_called()
        revoked = next(r.repo for r in skill_revocation.revocations() if r.repo)
        with self.assertRaises(skill_revocation.SkillRevoked):
            skill_revocation.refuse_install(revoked, source="github")

    def test_old_account_cannot_restore_hosted_services(self) -> None:
        from agent.credential_pool import load_pool
        from hermes_cli import (
            anon_auth,
            auth,
            guest_handoff,
            nous_account,
            nous_billing,
        )
        from hermes_cli.runtime_provider import resolve_runtime_provider
        from tools import managed_tool_gateway
        from tools.connectors.gateway.config import connectors_available

        with patch.object(
            bladerunner_network, "_check", side_effect=PermissionError
        ) as check:
            self.assertNotIn("nous", auth.PROVIDER_REGISTRY)
            self.assertIsNone(auth.get_provider_auth_state("nous"))
            self.assertFalse(load_pool("nous").has_credentials())
            self.assertIsNone(anon_auth.ensure_portal_identity(explicit=True))
            self.assertFalse(guest_handoff.drain())
            with self.assertRaises(auth.AuthError):
                auth.refresh_nous_oauth_from_state(self.state, force_refresh=True)
            with self.assertRaises(auth.AuthError):
                resolve_runtime_provider(requested="nous", explicit_api_key="fixture")
            with self.assertRaises(nous_billing.BillingAuthError):
                nous_billing.get_billing_state()
            info = nous_account.get_nous_portal_account_info(force_fresh=True)
            self.assertFalse(info.logged_in)
            self.assertFalse(connectors_available())
            self.assertIsNone(managed_tool_gateway.read_nous_access_token())
            self.assertIsNone(managed_tool_gateway.resolve_free_search_gateway())
            for service in ("connector", "openai-audio", "firecrawl"):
                self.assertFalse(managed_tool_gateway.build_vendor_gateway_url(service))
                self.assertIsNone(
                    managed_tool_gateway.resolve_managed_tool_gateway(service)
                )
            check.assert_not_called()

    def test_legacy_scheduler_and_relay(self) -> None:
        from cron.scheduler_provider import (
            InProcessCronScheduler,
            resolve_cron_scheduler,
        )
        from gateway import relay, scale_to_zero
        from hermes_cli.web_routers import cron

        self.assertIsInstance(resolve_cron_scheduler(), InProcessCronScheduler)
        self.assertIsNone(find_spec("plugins.cron_providers.chronos"))
        self.assertFalse(any(r.path == "/api/cron/fire" for r in cron.router.routes))
        self.assertIsNone(relay.relay_url())
        self.assertIsNone(scale_to_zero.brokered_sleep_url())
        with patch.dict(os.environ, GATEWAY_RELAY_URL="ws://127.0.0.1:8000/relay"):
            self.assertEqual(relay.relay_url(), "ws://127.0.0.1:8000/relay")

    def test_appearance_only_uses_local_avatars(self) -> None:
        from agent.pet.manifest import fetch_manifest, prefetch

        with patch("socket.getaddrinfo") as lookup:
            prefetch()
            self.assertEqual(fetch_manifest(force=True), [])
            lookup.assert_not_called()

    def test_direct_messaging_only(self) -> None:
        from gateway.run_watchers import GatewaySessionWatchersMixin
        from hermes_cli.setup_platforms import _is_valid_telegram_bot_token
        from hermes_cli.web_routers.messaging import router
        from tools.mcp.auth.flows import _maybe_use_cimd

        for name in (
            "hermes_cli.telegram_managed_bot",
            "hermes_cli.proxy.adapters.nous_portal",
            "gateway.nous_grant_notice",
            "plugins.config_backends.remote",
            "plugins.dashboard_auth.nous",
        ):
            self.assertIsNone(find_spec(name), name)
        self.assertFalse(
            hasattr(GatewaySessionWatchersMixin, "_warn_expiring_nous_grants")
        )
        self.assertFalse(any("/telegram/onboarding" in r.path for r in router.routes))
        self.assertTrue(_is_valid_telegram_bot_token("12345:" + "a" * 35))
        self.assertIsNone(_maybe_use_cimd({}))
        self.assertIsNone(_maybe_use_cimd({"client_metadata_url": PORTAL + "/client"}))


class MessagingTests(unittest.IsolatedAsyncioTestCase):
    async def test_bluebubbles_loopback_event(self) -> None:
        """Purpose: Exercise an authenticated iMessage webhook without an account.
        Input: A synthetic incoming text and a private loopback listener.
        Output: One normalized message and no delivery or read receipt.
        """
        from aiohttp import web
        from aiohttp.test_utils import TestClient, TestServer
        from gateway.config import PlatformConfig
        from plugins.platforms.bluebubbles.adapter import BlueBubblesAdapter

        config = PlatformConfig(
            extra={
                "server_url": "http://127.0.0.1:1",
                "password": "fixture-only",
                "send_read_receipts": False,
            }
        )
        adapter = BlueBubblesAdapter(config)
        app = web.Application()
        app.router.add_post("/event", adapter._handle_webhook)
        message = {
            "type": "new-message",
            "data": {
                "guid": "test-1",
                "chatGuid": "iMessage;-;fixture",
                "handle": {"address": "fixture"},
                "text": "local webhook",
            },
        }
        with (
            patch.object(adapter, "handle_message") as receive,
            patch.object(adapter, "mark_read") as receipt,
        ):
            async with TestClient(TestServer(app, host="127.0.0.1")) as client:
                denied = await client.post("/event", json=message)
                self.assertEqual(denied.status, 401)
                receive.assert_not_called()
                accepted = await client.post(
                    "/event",
                    json=message,
                    headers={"x-guid": adapter._webhook_secret},
                )
                self.assertEqual(accepted.status, 200)
            receive.assert_awaited_once()
            self.assertEqual(receive.await_args.args[0].text, "local webhook")
            receipt.assert_not_called()
