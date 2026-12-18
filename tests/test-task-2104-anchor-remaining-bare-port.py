#!/usr/bin/env python3
"""Task 2104: bare-port nohc exempt_patterns must be anchored (leading ':' + trailing non-digit lookahead)."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"


def load():
    d = tomllib.loads(TOML.read_text(encoding="utf-8"))
    return d["security"]["nohc_allowlist"]["exempt_patterns"]


def exempt(line, pats):
    return any(re.search(p, line) for p in pats)


class AnchoredBarePorts(unittest.TestCase):
    def setUp(self):
        self.pats = load()
        self.bare = [p for p in self.pats if re.search(r":\d+", p)]

    def test_every_bare_port_pattern_is_anchored(self):
        self.assertTrue(self.bare)
        for p in self.bare:
            self.assertTrue(p.endswith("(?![0-9])"), p)

    def test_exempt_ports_still_exempt(self):
        for port in ("8700", "8720", "8575", "11436", "8740", "11435", "9222", "8283"):
            self.assertTrue(exempt(f"url = http://h:{port}/x", self.pats), port)
            self.assertTrue(exempt(f"h:{port}", self.pats), port)

    def test_numeric_neighbours_not_exempt(self):
        for port in ("87001", "82830", "92220", "114360", "115350"):
            self.assertFalse(exempt(f"h:{port}", self.pats), port)

    def test_false_friend_comment_block(self):
        text = TOML.read_text(encoding="utf-8")
        for pair in ("3002 != 8302", "8888 != 8899", "11235 != 8235",
                     "3000 != 8300", "5432 != 8432", "2222 != 8222", ":8640"):
            self.assertIn(pair, text)


if __name__ == "__main__":
    unittest.main()
