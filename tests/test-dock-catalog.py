#!/usr/bin/env python3
# AI-hint: Cluster catalog discovery uses canonical SSOT service names, account entitlement, and fail-closed probes.
"""Discover remotely hosted apps and services from the canonical cluster catalog."""

from __future__ import annotations

import asyncio
import os
import sys
import tomllib
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / "usr/lib/mios/agent-pipe"), str(ROOT / "usr/lib/mios")]

from mios_pipe import dock_catalog as catalog  # noqa: E402
from mios_pipe.routing import portal_home  # noqa: E402

MERGED = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
HOME = portal_home.home_config(MERGED)
SSOT = portal_home.ssot_facts(MERGED, HOME)
TAILNET = {"suffix": "tail-test.ts.net"}
ROWS = catalog.named_rows(MERGED, SSOT, TAILNET)


class Catalog(unittest.IsolatedAsyncioTestCase):
    def test_canonical_shared_addresses_and_no_invented_suffix(self):
        self.assertTrue(ROWS)
        self.assertEqual(len({r["id"] for r in ROWS}), len(ROWS))
        ids = {r["service"] for r in ROWS}
        self.assertIn("code-server", ids)
        self.assertEqual(next(r for r in ROWS if r["service"] == "guacamole")["href"],
                         "https://guacamole.tail-test.ts.net/guacamole/")
        self.assertEqual(catalog.named_rows(MERGED, SSOT, {"suffix": "evil.example.com/@"}), [])

    def test_remote_apps_come_from_ssot_order(self):
        apps = catalog.remote_apps(MERGED)
        self.assertEqual([a["service"] for a in apps], MERGED["remote"]["apps"]["order"])
        self.assertTrue(all(a["kind"] == "remote-app" for a in apps))

    async def test_entitlement_filters_services(self):
        async def ask(_sql, values):
            return [{"uid": values["uid"], "meta": {"services": ["open-webui"]}}]

        async def discovered():
            return [
                {"id": "mios-svc-open-webui", "kind": "service", "service": "open-webui",
                 "name": "Open WebUI", "href": "https://open-webui.tail-test.ts.net/", "state": "online"},
                {"id": "mios-svc-forge", "kind": "service", "service": "forge",
                 "name": "Forge", "href": "https://forge.tail-test.ts.net/", "state": "online"},
            ]

        status, body = await catalog.get(ask, 2000, "member", discover_rows=discovered,
                                         may_use=lambda person, service: service in person["meta"]["services"])
        self.assertEqual(status, 200)
        self.assertEqual([row["service"] for row in body["services"]], ["open-webui"])
        self.assertEqual(body["services"][0]["href"], "https://open-webui.tail-test.ts.net/")

    async def test_offline_service_is_not_launchable(self):
        async def ask(_sql, _values):
            return [{"uid": 1000, "meta": {}}]

        async def discovered():
            return [{"id": "mios-svc-portal", "kind": "service", "service": "portal",
                     "name": "Portal", "href": "https://portal.tail-test.ts.net/", "state": "offline"}]

        status, body = await catalog.get(ask, 1000, "owner", discover_rows=discovered,
                                         may_use=lambda *_: True)
        self.assertEqual(status, 200)
        self.assertEqual(body["services"][0]["href"], "")

    async def test_unknown_account_and_outage(self):
        async def missing(_sql, _values):
            return []
        async def down(_sql, _values):
            return None
        self.assertEqual(await catalog.get(missing, 1000, "owner", discover_rows=lambda: []), (403, None))
        self.assertEqual(await catalog.get(down, 1000, "owner", discover_rows=lambda: []), (503, None))


if __name__ == "__main__":
    unittest.main()
