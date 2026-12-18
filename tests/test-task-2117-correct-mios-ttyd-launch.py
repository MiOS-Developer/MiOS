#!/usr/bin/env python3
"""Task 2117: no upstream-default ttyd port literals (7681/7682) in the ttyd units or launcher."""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FILES = [
    "usr/libexec/mios/mios-ttyd-launch",
    "usr/lib/systemd/system/mios-ttyd-bash.service",
    "usr/lib/systemd/system/mios-ttyd-powershell.service",
]
STALE = re.compile(r"\b768[12]\b")


class TtydPorts(unittest.TestCase):
    def test_no_stale_literals(self):
        for rel in FILES:
            text = (ROOT / rel).read_text()
            self.assertIsNone(STALE.search(text), f"stale ttyd port literal in {rel}")

    def test_detector_catches_stale(self):
        self.assertTrue(STALE.search("${MIOS_PORT_TTYD_BASH:-7681}"))
        self.assertTrue(STALE.search("terminal on port 7682 for"))
        self.assertIsNone(STALE.search("port 18682 or 76821"))

    def test_launcher_has_no_port_fallback_diverging_from_ssot(self):
        text = (ROOT / FILES[0]).read_text()
        for m in re.finditer(r"MIOS_PORT_TTYD_\w+:-(\d+)", text):
            self.assertNotIn(m.group(1), ("7681", "7682"))


if __name__ == "__main__":
    unittest.main()
