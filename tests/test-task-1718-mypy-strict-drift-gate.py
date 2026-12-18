#!/usr/bin/env python3
"""Task 1718: the mypy --strict include-set and its shrink plan live in mios.toml."""
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def _load(rel):
    with open(os.path.join(ROOT, rel), "rb") as fh:
        return tomllib.load(fh)


class MypyStrictGate(unittest.TestCase):
    def setUp(self):
        self.cfg = _load("usr/share/mios/mios.toml").get("typing", {}).get("mypy")

    def test_table_present_with_shrink_plan(self):
        self.assertIsNotNone(self.cfg, "[typing.mypy] missing from mios.toml")
        self.assertTrue(self.cfg["strict_files"])
        self.assertIn("promote", self.cfg["shrink_plan"].lower())

    def test_listed_files_exist_and_disjoint(self):
        strict, nxt = self.cfg["strict_files"], self.cfg["next_files"]
        for rel in strict + nxt:
            self.assertTrue(os.path.isfile(os.path.join(ROOT, rel)), rel)
        self.assertFalse(set(strict) & set(nxt))

    def test_resolver_is_queued_for_strict(self):
        every = self.cfg["strict_files"] + self.cfg["next_files"]
        self.assertIn("usr/lib/mios/mios_toml.py", every)

    def test_gate_files_are_in_strict_set(self):
        # negative: a file the gate checks but the SSOT does not list is drift
        gate = _load("pyproject.toml")["tool"]["mypy"]["files"]
        self.assertEqual(sorted(set(gate) - set(self.cfg["strict_files"])), [])

    def test_strict_set_is_clean_under_mypy(self):
        if not shutil.which("mypy"):
            self.skipTest("mypy not installed")
        r = subprocess.run(["mypy", "--config-file", "pyproject.toml"], cwd=ROOT,
                           capture_output=True, text=True, timeout=300)
        self.assertEqual(r.returncode, 0, r.stdout[-800:])

    def test_untyped_function_fails_strict(self):
        if not shutil.which("mypy"):
            self.skipTest("mypy not installed")
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "m.py")
            with open(p, "w") as fh:
                fh.write("def f(x):\n    return x\n")
            r = subprocess.run(["mypy", "--strict", p], capture_output=True, text=True)
            self.assertNotEqual(r.returncode, 0)
            with open(p, "w") as fh:
                fh.write("def f(x: int) -> int:\n    return x\n")
            r = subprocess.run(["mypy", "--strict", p], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stdout)


if __name__ == "__main__":
    unittest.main()
