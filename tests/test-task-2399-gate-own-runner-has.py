#!/usr/bin/env python3
"""The drift gate defines at least [drift.runner].min_checks check functions."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
with open(ROOT / "usr" / "share" / "mios" / "mios.toml", "rb") as _f:
    CFG = tomllib.load(_f)["drift"]["runner"]
GATE = ROOT / CFG["script"]
NAME_RE = re.compile(CFG["check_name_pattern"])

DEF_RE = re.compile(r"^([A-Za-z0-9_]+)\s*\(\)\s*\{", re.M)


def defined_checks(text):
    return [n for n in DEF_RE.findall(text) if NAME_RE.match(n)]


class GateRunnerWiring(unittest.TestCase):
    def test_gate_has_checks(self):
        self.assertGreaterEqual(len(defined_checks(GATE.read_text())), CFG["min_checks"])


if __name__ == "__main__":
    unittest.main()
