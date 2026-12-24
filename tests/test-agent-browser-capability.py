#!/usr/bin/env python3
# AI-hint: Asserts the agent browser stays off a Blade unless it has the agent-browser capability: [blade].type and the desktop archetype grant it, and [blade].type grants every capability there is, the worker browser requires it in [blade.requires] (its generated drop-in conditions on the marker), the primary stays seat_side with `mios-hermes-browser allowed` as its ExecCondition in the SSOT and the rendered unit, and mios-cdp-fetch reports a disabled host at once instead of polling a port nothing will open.
# AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-hermes-browser, usr/libexec/mios/mios-cdp-fetch
# AI-doc: usr/share/doc/mios/manual/tests.md
import os
import subprocess
import sys
import tempfile
import threading
import tomllib
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CAP = "agent-browser"


def ssot() -> dict:
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
        return tomllib.load(f)


class AgentBrowserCapability(unittest.TestCase):
    def test_the_default_role_grants_every_capability(self):
        blade = ssot()["blade"]
        arche = blade["archetypes"]
        every = {cap for caps in arche.values() for cap in caps}
        self.assertIn(CAP, every)
        self.assertEqual(set(arche[blade["type"]]), every, "[blade].type leaves a feature off")

    def test_the_default_and_desktop_archetypes_grant_it(self):
        arche = ssot()["blade"]["archetypes"]
        self.assertEqual(sorted(n for n, caps in arche.items() if CAP in caps), ["desktop", "hybrid"])

    def test_the_worker_browser_requires_it_and_the_primary_asks_the_launcher(self):
        data = ssot()
        blade = data["blade"]
        self.assertIn(CAP, blade["requires"]["mios-hermes-browser-worker"])
        # The primary is the seat's browser: a capability a seat lacks cannot gate it.
        self.assertIn("mios-hermes-browser", blade["seat_side"])
        self.assertNotIn("mios-hermes-browser", blade["requires"])
        gate = "/usr/libexec/mios/mios-hermes-browser allowed"
        svc = data["units"]["mios-hermes-browser.service"]["Service"]
        self.assertEqual(svc.get("ExecCondition"), gate)
        unit = (ROOT / "usr/lib/systemd/system/mios-hermes-browser.service").read_text()
        self.assertIn(f"\nExecCondition={gate}\n", unit)

    def test_generated_dropin_conditions_on_the_marker(self):
        text = (ROOT / "usr/share/mios/dropins/blade-agent-browser.conf").read_text()
        self.assertIn(f"ConditionPathExists=/etc/mios/blade.d/{CAP}\n", text)

    def test_cdp_fetch_stops_at_once_on_a_disabled_host(self):
        asked = []

        class NoBrowser(BaseHTTPRequestHandler):
            def answer(self):
                asked.append(f"{self.command} {self.path}")
                self.send_error(503)

            do_GET = do_PUT = answer

            def log_message(self, *_):
                pass

        server = HTTPServer(("127.0.0.1", 0), NoBrowser)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        with tempfile.TemporaryDirectory() as tmp:
            launcher = Path(tmp, "mios-hermes-browser")
            launcher.write_text(
                f'#!/bin/sh\necho "$@" >>{tmp}/started\necho "agent browser disabled on this host" >&2\nexit 3\n'
            )
            launcher.chmod(0o755)
            done = subprocess.run(
                [ROOT / "tools/lib/miosd.sh", "mios-cdp-fetch", "http://example.invalid/"],
                env={
                    **os.environ,
                    "PATH": f"{tmp}:{os.environ['PATH']}",
                    "MIOS_SERVICES_WEBTOOLS_CDP_URL": f"http://127.0.0.1:{server.server_port}",
                },
                capture_output=True,
                text=True,
                timeout=60,
            )
            if done.returncode == 127:
                self.skipTest(done.stderr.strip())
            self.assertEqual(Path(tmp, "started").read_text(), "ensure\n")
        self.assertEqual(done.returncode, 1, done.stderr)
        self.assertEqual(done.stdout, "")
        self.assertIn("agent browser disabled", done.stderr)
        self.assertEqual(asked, ["GET /json/version"], "a disabled host is asked once, never polled")


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False, verbosity=2).result.wasSuccessful() else 1)
