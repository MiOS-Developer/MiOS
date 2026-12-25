#!/usr/bin/env python3
"""Task 1989: the [units.*] generator is registered in [laws.projection_registry]."""
import os, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")


def surfaces():
    with open(TOML, "rb") as f:
        return tomllib.load(f)["laws"]["projection_registry"]["surfaces"]


class UnitRegistry(unittest.TestCase):
    def test_unit_generator_and_check_registered(self):
        hits = [s for s in surfaces() if s["check"] == "check_unit_projection"]
        self.assertEqual(len(hits), 1)
        self.assertEqual(hits[0]["generator"], "tools/native/mios-unit-gen/src/lib.rs")
        for word in ("--check", "--selftest", "[units.*]"):
            self.assertIn(word, hits[0]["output"])


if __name__ == "__main__":
    unittest.main()
