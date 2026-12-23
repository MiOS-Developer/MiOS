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
        projected = launch.catalog(VENDOR)
        self.assertEqual(projected["present"], False)
        self.assertEqual(projected["apps"], [])
        self.assertEqual(launch.plan_launch(VENDOR, "editor")["ok"], False)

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


if __name__ == "__main__":
    unittest.main()
