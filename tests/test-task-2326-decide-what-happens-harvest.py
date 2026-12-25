#!/usr/bin/env python3
"""The _harvest staging area has a decided end state and a file ceiling."""
import os, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
try:
    import tomllib
except ModuleNotFoundError:
    import tomli as tomllib


class HarvestEndState(unittest.TestCase):
    def test_ssot_decides_end_state(self):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            h = tomllib.load(fh)["docs"]["harvest"]
        self.assertEqual(h["end_state"], "appendix")
        self.assertGreater(h["max_files"], 0)


if __name__ == "__main__":
    unittest.main()
