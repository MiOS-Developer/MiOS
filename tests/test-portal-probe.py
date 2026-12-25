#!/usr/bin/env python3
# AI-hint: Runs mios-portal-probe against the installed MiOS-Portal, with MIOS_PORTAL_LIVE=1: layout, pinned panels, assistants and egress must pass, and planted egress must fail. Its checks on a stand-in browser are rows of the mios-tests portal table.
# AI-related: usr/libexec/mios/mios-portal-probe, src/mios-rs/mios-tests/src/portal/served_pages.rs, usr/share/mios/mios.toml
"""Each case launches a headless instance of its own (never the operator's)."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.environ.get("MIOS_ROOT") or os.path.normpath(os.path.join(HERE, ".."))
PROBE = os.path.join(REPO, "usr/libexec/mios/mios-portal-probe")
LIVE = os.environ.get("MIOS_PORTAL_LIVE") == "1"


@unittest.skipUnless(LIVE, "set MIOS_PORTAL_LIVE=1 to launch headless MiOS-Portal instances")
class TestLive(unittest.TestCase):
    def probe(self, *argv):
        out = tempfile.mkdtemp(prefix="portal-probe-", dir=os.environ.get("MIOS_PORTAL_PROBE_DIR"))
        if not os.environ.get("MIOS_PORTAL_PROBE_DIR"):
            # Evidence is opt-in: only a caller-supplied MIOS_PORTAL_PROBE_DIR keeps the output.
            self.addCleanup(shutil.rmtree, out, True)
        r = subprocess.run([sys.executable, "-I", PROBE, *argv, "--out", out], capture_output=True, text=True, timeout=600)
        with open(os.path.join(out, "result.json"), encoding="utf-8") as fh:
            return r, json.load(fh)

    def test_positive_layout(self):
        r, res = self.probe("layout")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(res["ok"])

    def test_positive_what_comes_next_in_a_page_lies_under_the_pinned_panels(self):
        r, res = self.probe("beyond")
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_positive_the_browser_still_asks_an_assistant_on_the_web(self):
        r, res = self.probe("assistants")
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_positive_no_egress(self):
        r, res = self.probe("egress")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("firefox-bin", res["tracked_processes"].values())

    def test_negative_planted_lookup_fails(self):
        r, res = self.probe("egress", "--seconds", "20", "--plant-url", "http://mios-egress-probe.invalid/")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("mios-egress-probe.invalid", res["non_loopback_hosts"])

    def test_negative_planted_socket_fails(self):
        r, res = self.probe("egress", "--seconds", "20", "--plant-url", "http://192.0.2.1/")
        self.assertNotEqual(r.returncode, 0)
        self.assertTrue(any(p.startswith("192.0.2.1:80 ") for p in res["non_loopback_peers"]), res["non_loopback_peers"])


if __name__ == "__main__":
    unittest.main()
