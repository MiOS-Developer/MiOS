#!/usr/bin/env python3
"""Task 1990: AI-plane unit Environment= endpoints resolve from [ports], not bare literals."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
UNITS = ROOT / "usr/lib/systemd/system"
BARE = re.compile(r"^Environment=\S*(?:URL|ENDPOINT|CDP\w*)=\S*?(?:localhost|127\.0\.0\.1):\d{4,5}")
BARE_CDP_PORT = re.compile(r"^Environment=\w*CDP_PORT=\d+\s*$")


def flatten(v):
    if isinstance(v, str):
        yield v
    elif isinstance(v, list):
        for i in v:
            yield from flatten(i)
    elif isinstance(v, dict):
        for i in v.values():
            yield from flatten(i)


def bare_env_lines(text):
    return [l for l in text.splitlines() if BARE.match(l) or BARE_CDP_PORT.match(l)]


class T(unittest.TestCase):
    def test_units_have_no_bare_endpoint(self):
        for name in ("hermes-worker.service", "mios-hermes-browser-worker.service",
                     "mios-hermes-browser.service"):
            self.assertEqual(bare_env_lines((UNITS / name).read_text()), [], name)

    def test_worker_cdp_port_from_ssot(self):
        ports = tomllib.loads(TOML.read_text())["ports"]
        self.assertIn("chrome_cdp_worker", ports)
        unit = (UNITS / "mios-hermes-browser-worker.service").read_text()
        self.assertIn("HERMES_BROWSER_CDP_PORT=${MIOS_PORTS_CHROME_CDP_WORKER:-%d}" % ports["chrome_cdp_worker"], unit)

    def test_generated_toml_matches_unit(self):
        strings = list(flatten(tomllib.loads(TOML.read_text())["units"]["mios-hermes-browser-worker.service"]))
        self.assertTrue(any("HERMES_BROWSER_CDP_PORT=${MIOS_PORTS_CHROME_CDP_WORKER:-" in s for s in strings))
        self.assertFalse(any(re.fullmatch(r"HERMES_BROWSER_CDP_PORT=\d+", s) for s in strings))

    def test_negative_detector(self):
        self.assertTrue(bare_env_lines("Environment=SEARXNG_URL=http://localhost:8888"))
        self.assertTrue(bare_env_lines("Environment=HERMES_BROWSER_CDP_PORT=9223"))
        self.assertFalse(bare_env_lines("Environment=HERMES_BROWSER_CDP_PORT=${MIOS_PORTS_CHROME_CDP_WORKER:-9223}"))
        self.assertFalse(bare_env_lines("Environment=SEARXNG_URL=http://${MIOS_NETWORK_LOOPBACK:-127.0.0.1}:${MIOS_PORTS_SEARXNG}"))


if __name__ == "__main__":
    unittest.main()
