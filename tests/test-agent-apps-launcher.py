#!/usr/bin/env python3
# AI-hint: Optional GUI sidecar launcher catalog is SSOT-driven, fail-closed, and never builds or starts an image.
"""Launcher orchestration for the optional graphical agent-apps sidecar."""

from __future__ import annotations

import os
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / "usr/lib/mios/agent-pipe"), str(ROOT / "usr/lib/mios")]

from mios_pipe import agent_apps_launch as launch  # noqa: E402

VENDOR = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
FIXTURE = {
    "agent_cli": {
        "desktop_apps": {
            "auto_start": False,
            "default_apps": ["editor", "chat"],
            "apps": {
                "editor": {"label": "Editor", "entrypoint": "/usr/bin/editor", "dock_icon": "text-editor"},
                "chat": {"label": "Chat", "entrypoint": "/usr/bin/chat"},
            },
        }
    }
}


class Launcher(unittest.TestCase):
    def test_absent_sidecar_is_an_empty_optional_catalog(self):
        projected = launch.catalog({})
        self.assertEqual(projected["present"], False)
        self.assertEqual(projected["apps"], [])
        self.assertEqual(launch.plan_launch({}, "editor")["ok"], False)

    def test_combined_policy_does_not_imply_installation(self):
        projected = launch.catalog(VENDOR)
        self.assertTrue(projected["declared"])
        self.assertFalse(projected["present"])
        self.assertEqual(len(projected["apps"]), 11)
        self.assertEqual({row["id"] for row in projected["apps"] if row["quarantined"]}, {"vibe", "zcode"})
        for row in projected["apps"]:
            self.assertFalse(row["payload_present"])
            self.assertFalse(row["launch_admitted"])
            self.assertEqual(row["desktop_id"], f"mios-agent-apps.{row['id']}.desktop")
            self.assertNotIn("entrypoint", row)

    def test_verified_receipt_only_marks_exact_members(self):
        receipt = {"schema_version": 1, "image_id": "sha256:" + "a" * 64,
                   "image_digest": "sha256:" + "b" * 64,
                   "apps": [{"id": "chatgpt", "desktop_id": "mios-agent-apps.chatgpt.desktop",
                             "payload_present": True, "launch_admitted": False}]}
        projected = launch.catalog(VENDOR, verified_projection=receipt)
        self.assertTrue(projected["installation_verified"])
        self.assertEqual(projected["image_digest"], receipt["image_digest"])
        self.assertEqual([r["id"] for r in projected["apps"] if r["payload_present"]], ["chatgpt"])
        bad = {**receipt, "apps": [{**receipt["apps"][0], "id": "vibe", "desktop_id": "mios-agent-apps.vibe.desktop"}]}
        for rejected in (bad, {**receipt, "image_digest": "latest"},
                         {**receipt, "apps": [{**receipt["apps"][0], "launch_admitted": True}]},
                         {**receipt, "apps": [{**receipt["apps"][0], "desktop_id": "other.desktop"}]}):
            with self.assertRaises(ValueError):
                launch.catalog(VENDOR, verified_projection=rejected)
        self.assertFalse(launch.plan_launch(VENDOR, "mios-agent-apps.chatgpt.desktop")["ok"])

    def test_fixture_catalog_never_admits_launch(self):
        projected = launch.catalog(FIXTURE)
        self.assertEqual([row["app"] for row in projected["apps"]], ["editor", "chat"])
        self.assertTrue(all(row["launch_admitted"] is False for row in projected["apps"]))
        plan = launch.plan_launch(FIXTURE, "mios-agent-apps.editor")
        self.assertEqual(plan["ok"], False)
        self.assertEqual(plan["launch_admitted"], False)
        self.assertIn("broker", plan["reason"])

    def test_autostart_and_unknown_apps_fail_closed(self):
        bad = {"agent_cli": {"desktop_apps": {**FIXTURE["agent_cli"]["desktop_apps"], "auto_start": True}}}
        self.assertIn("autostart", launch.plan_launch(bad, "editor")["reason"])
        self.assertEqual(launch.plan_launch(FIXTURE, "missing")["reason"], "unknown optional GUI app")

    def test_negative_relative_entrypoint_is_rejected(self):
        broken = {"agent_cli": {"desktop_apps": {"default_apps": ["editor"],
                                                "apps": {"editor": {"label": "Editor", "entrypoint": "editor"}}}}}
        with self.assertRaises(ValueError):
            launch.catalog(broken)


class Endpoint(unittest.IsolatedAsyncioTestCase):
    async def test_get_projects_declared_unavailable_rows_without_entrypoints(self):
        async def ask(_sql, _params):
            return [{"uid": 1000, "name": "user"}]

        status, body = await launch.get(ask, 1000, "user", merged=VENDOR)
        self.assertEqual(status, 200)
        self.assertTrue(body["declared"])
        self.assertFalse(body["present"])
        self.assertEqual(len(body["apps"]), 11)
        blob = str(body)
        self.assertNotIn("entrypoint", blob)
        self.assertNotIn("/usr/bin/chatgpt", blob)
        for row in body["apps"]:
            self.assertEqual(row["id"], row["app"])
            self.assertEqual(row["desktop_id"], f"mios-agent-apps.{row['id']}.desktop")
            self.assertFalse(row["payload_present"])
            self.assertFalse(row["launch_admitted"])
            self.assertNotIn("entrypoint", row)

    async def test_get_stays_fail_closed_when_the_account_is_unknown(self):
        async def ask(_sql, _params):
            return []

        status, body = await launch.get(ask, 1000, "user", merged=VENDOR)
        self.assertEqual(status, 403)
        self.assertIsNone(body)


class PortalRoute(unittest.TestCase):
    def test_agent_apps_route_returns_catalog_without_runnable_paths(self):
        from unittest.mock import patch

        from fastapi import FastAPI
        from fastapi.testclient import TestClient

        app = FastAPI()
        app.include_router(launch.router)

        def account(_scope):
            return 1000, "user"

        async def ask(_sql, _params):
            return [{"uid": 1000, "name": "user"}]

        with patch.object(launch.dock_pins, "_account", account), \
                patch.object(launch.shared_login, "enabled", return_value=True), \
                patch.object(launch.shared_login, "ask", ask), \
                patch.object(launch.portal_home, "_merged", return_value=VENDOR):
            client = TestClient(app)
            response = client.get("/portal/agent-apps")
        self.assertEqual(response.status_code, 200)
        body = response.json()
        self.assertTrue(body["declared"])
        self.assertFalse(body["present"])
        self.assertEqual({row["id"] for row in body["apps"] if row["quarantined"]}, {"vibe", "zcode"})
        for row in body["apps"]:
            self.assertNotIn("entrypoint", row)
            self.assertFalse(row["launch_admitted"])
        self.assertNotIn("/usr/bin/", response.text)
        self.assertNotIn("/opt/", response.text)


if __name__ == "__main__":
    unittest.main()
