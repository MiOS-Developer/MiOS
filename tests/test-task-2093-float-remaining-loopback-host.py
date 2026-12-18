#!/usr/bin/env python3
"""Task 2093: the dashboard and opencode-gateway units float the loopback host.

Run: python3 tests/test-task-2093-float-remaining-loopback-host.py
"""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UNITS = [
    ROOT / "usr/lib/systemd/system/hermes-dashboard.service",
    ROOT / "usr/lib/systemd/system/mios-opencode-gateway.service",
]
FLOAT = "${MIOS_NETWORK_LOOPBACK:-127.0.0.1}"
IP = re.compile(r"\b\d{1,3}(?:\.\d{1,3}){3}\b")


def strip_floats(text):
    return text.replace(FLOAT, "")


def render(text, env):
    """Build-render substitution of ${VAR:-default}, as the unit renderer does."""
    return re.sub(r"\$\{(MIOS_[A-Z0-9_]+):-([^}]*)\}",
                  lambda m: env.get(m.group(1)) or m.group(2), text)


def bare_literals(text):
    out = []
    for n, line in enumerate(strip_floats(text).splitlines(), 1):
        if line.lstrip().startswith("#"):
            continue
        out += [(n, m) for m in IP.findall(line)]
    return out


class FloatLoopback(unittest.TestCase):
    def test_no_bare_loopback_literal(self):
        for u in UNITS:
            self.assertEqual(bare_literals(u.read_text()), [], u.name)

    def test_host_lines_use_floated_form(self):
        dash = UNITS[0].read_text()
        self.assertRegex(dash, r"--host \$\{MIOS_NETWORK_LOOPBACK:-127\.0\.0\.1\} \\")
        gw = UNITS[1].read_text()
        self.assertIn("Environment=MIOS_OPENCODE_HOST=" + FLOAT + "\n", gw)

    def test_default_render_is_byte_identical_loopback(self):
        for u in UNITS:
            text = u.read_text()
            rendered = render(text, {})
            # other floated defaults (e.g. ${MIOS_PORTS_*:-N}) render to their defaults too
            self.assertEqual(rendered, render(text.replace(FLOAT, "127.0.0.1"), {}))
            self.assertNotIn("${MIOS_NETWORK_LOOPBACK", rendered)
            self.assertIn("127.0.0.1", rendered)
            self.assertNotIn("MIOS_NETWORK_LOOPBACK", rendered)

    def test_ssot_override_reaches_both_units(self):
        for u in UNITS:
            self.assertIn("::1", render(u.read_text(), {"MIOS_NETWORK_LOOPBACK": "::1"}))

    def test_network_loopback_key_exists_in_ssot(self):
        toml = (ROOT / "usr/share/mios/mios.toml").read_text()
        self.assertRegex(toml, r"(?m)^\[network\]")
        self.assertRegex(toml, r"(?m)^loopback\s*=\s*\"127\.0\.0\.1\"")

    # negative cases
    def test_scanner_flags_bare_literal(self):
        self.assertTrue(bare_literals("ExecStart=x --host 127.0.0.1 \\\n"))
        self.assertTrue(bare_literals("Environment=MIOS_OPENCODE_HOST=127.0.0.1\n"))

    def test_scanner_ignores_floated_and_comments(self):
        self.assertEqual(bare_literals("a=" + FLOAT + "\n# note 127.0.0.1\n"), [])


if __name__ == "__main__":
    unittest.main()
