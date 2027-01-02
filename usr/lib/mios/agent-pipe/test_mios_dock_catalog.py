# AI-hint: Tests of the Dock's service catalog: one row per service, shared tailnet addresses, access rights before discovery, live state.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/dock_catalog.py, usr/lib/mios/agent-pipe/mios_pipe/dock_pins.py
"""Native dock catalog: one account, canonical shared addresses, live state."""
import asyncio
import json
import pathlib
import sys
import tomllib
import unittest
from unittest import mock

import httpx
from fastapi import Request

HERE = pathlib.Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
from mios_pipe import dock_catalog as catalog, dock_pins
from mios_pipe.routing import portal_home

ROOT = HERE.parents[3]
MERGED = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
HOME = portal_home.home_config(MERGED)
SSOT = portal_home.ssot_facts(MERGED, HOME)
TAILNET = {"suffix": "tail-test.ts.net"}
ROWS = catalog.named_rows(MERGED, SSOT, TAILNET)


class Catalog(unittest.IsolatedAsyncioTestCase):
    def test_existing_ids_deduplicate_and_use_shared_not_local(self):
        self.assertEqual(len({r["id"] for r in ROWS}), len(ROWS))
        code = next(r for r in ROWS if r["service"] == "code-server")
        self.assertEqual(code["id"], "mios-svc-code-server")
        self.assertEqual(code["local_id"], code["id"])
        self.assertEqual(code["href"], "https://code-server.tail-test.ts.net/")
        self.assertNotIn("rdp-gnome", {r["service"] for r in ROWS})
        self.assertEqual(next(r for r in ROWS if r["service"] == "guacamole")["href"],
                         "https://guacamole.tail-test.ts.net/guacamole/")
        self.assertEqual(next(r for r in ROWS if r["service"] == "agent-share")["href"],
                         "https://agent-share.tail-test.ts.net/share/")
        self.assertEqual(catalog.named_rows(MERGED, SSOT, {"suffix": "evil.example.com/@"}), [])

    async def test_entitlement_before_catalog_discovery(self):
        from mios_pipe.auth import _may_use
        code = {**next(r for r in ROWS if r["service"] == "code-server"), "state": "online"}
        forge = {**next(r for r in ROWS if r["service"] == "forge"), "state": "offline"}
        discover = mock.AsyncMock(return_value=[code, forge])
        ask = mock.AsyncMock(return_value=[])
        self.assertEqual(await catalog.get(ask, 2000, "guest", discover_rows=discover), (403, None))
        discover.assert_not_awaited()
        ask.return_value = None
        self.assertEqual(await catalog.get(ask, 2000, "guest", discover_rows=discover), (503, None))
        discover.assert_not_awaited()
        ask.return_value = [{"uid": 2000, "meta": {"services": ["forge"]}}]
        code_status, answer = await catalog.get(ask, 2000, "guest", discover_rows=discover, may_use=_may_use)
        self.assertEqual(code_status, 200)
        self.assertEqual([r["id"] for r in answer["services"]], ["mios-svc-forge"])
        self.assertEqual(answer["services"][0]["href"], "")
        ask.return_value = [{"uid": 1000, "meta": {}}]
        code_status, answer = await catalog.get(ask, 1000, "owner", discover_rows=discover, may_use=_may_use)
        self.assertEqual(code_status, 200)
        self.assertEqual(answer["services"][0]["href"], code["href"])
        self.assertEqual(answer["services"][1]["href"], "")
        ask.assert_awaited_with(catalog.READ, {"uid": 1000, "name": "owner"})

    async def test_revocation_during_probe(self):
        ask = mock.AsyncMock(side_effect=[[{"uid": 1000, "meta": {}}], []])
        discover = mock.AsyncMock(return_value=[{**ROWS[0], "state": "online"}])
        self.assertEqual(await catalog.get(ask, 1000, "owner", discover_rows=discover), (403, None))

    async def test_live_status_and_transport_failure(self):
        for status in (200, 302, 401, 403, 404, 503):
            async with httpx.AsyncClient(transport=httpx.MockTransport(lambda req: httpx.Response(status))) as client:
                result = await catalog._probe(client, "https://code-server.tail-test.ts.net/")
            self.assertEqual(result, "online" if status in (200, 302, 401) else "offline")
        async with httpx.AsyncClient(transport=httpx.MockTransport(
                lambda req: (_ for _ in ()).throw(httpx.ConnectError("offline")))) as client:
            self.assertEqual(await catalog._probe(client, "https://code-server.tail-test.ts.net/"), "offline")

    async def test_native_endpoint_never_accepts_tailnet_or_missing_peer(self):
        def request(scope):
            return Request({"type": "http", "method": "GET", "path": catalog.PATH, **scope})
        with mock.patch.object(dock_pins.shared_login, "enabled", return_value=True), \
                mock.patch.object(dock_pins, "_account", return_value=None):
            response = await catalog.dock_catalog(request({"mios_tailnet": True}))
            self.assertEqual(response.status_code, 404)
            response = await catalog.dock_catalog(request({"headers": [(b"x-user", b"owner")]}))
            self.assertEqual(response.status_code, 403)
        with mock.patch.object(dock_pins.shared_login, "enabled", return_value=True), \
                mock.patch.object(dock_pins, "_account", return_value=(1000, "owner")), \
                mock.patch.object(catalog, "get", new=mock.AsyncMock(return_value=(200, {"services": []}))) as get:
            response = await catalog.dock_catalog(request({}))
            self.assertEqual(response.status_code, 200)
            get.assert_awaited_once_with(dock_pins.shared_login.ask, 1000, "owner")
            self.assertEqual(response.headers["cache-control"], "no-store")

    async def test_cache_and_generation_refresh(self):
        async def probe(client, href):
            return "online"
        raw = json.dumps({"MagicDNSSuffix": TAILNET["suffix"]}).encode()
        call = mock.AsyncMock(return_value=(0, raw))
        with mock.patch.object(portal_home, "_merged", return_value=MERGED), \
                mock.patch.object(portal_home, "_run", call), \
                mock.patch.object(catalog, "_probe", side_effect=probe), \
                mock.patch.object(catalog, "_CACHE", None):
            first, second = await asyncio.gather(catalog.discover(), catalog.discover())
            self.assertEqual(first, second)
            call.assert_awaited_once()
            catalog._CACHE = (0, first)
            with mock.patch.object(catalog, "_probe", new=mock.AsyncMock(return_value="offline")):
                refreshed = await catalog.discover()
            services = [row for row in refreshed if row["kind"] == "service"]
            self.assertTrue(services)
            self.assertTrue(all(row["state"] == "offline" for row in services))
            self.assertEqual(call.await_count, 2)


if __name__ == "__main__":
    unittest.main()
