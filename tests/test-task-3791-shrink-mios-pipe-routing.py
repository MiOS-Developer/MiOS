#!/usr/bin/env python3
"""Task 3791: portal.py's registered oversize line count equals its measured count, and both are below 840."""
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PIPE = ROOT / "usr/lib/mios/agent-pipe"
PORTAL = PIPE / "mios_pipe/routing/portal.py"
KEY = "mios_pipe/routing/portal.py"


def registered():
    cfg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
    return {e["path"]: e["lines"] for e in cfg["refactor"]["oversize"]}[KEY]


def agrees(text, reg):
    return len(text.splitlines()) == reg


class ShrinkPortal(unittest.TestCase):
    def test_register_matches_measured(self):
        self.assertTrue(agrees(PORTAL.read_text(encoding="utf-8"), registered()))

    def test_both_went_down(self):
        self.assertLess(registered(), 840)
        self.assertLess(len(PORTAL.read_text(encoding="utf-8").splitlines()), 840)

    def test_extracted_module_holds_the_helpers(self):
        t = (PIPE / "mios_pipe/routing/portal_config.py").read_text(encoding="utf-8")
        for n in ("def run_db_reseed_bg", "def portal_theme_check", "def portal_config_status"):
            self.assertIn(n, t)
        self.assertNotIn("def _portal_theme_check", PORTAL.read_text(encoding="utf-8"))

    def test_negative_added_line_disagrees(self):
        self.assertFalse(agrees(PORTAL.read_text(encoding="utf-8") + "# x\n", registered()))


if __name__ == "__main__":
    unittest.main()
