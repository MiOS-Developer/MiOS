#!/usr/bin/env python3
# AI-hint: Enforces the shrink-only ceilings on top-level tests/ files declared in [tests] of mios.toml.
# AI-related: usr/share/mios/mios.toml, tests/run-suites.sh
import glob
import os
import tempfile
import unittest

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    import tomli as tomllib  # type: ignore

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
KINDS = {
    "max_toplevel_py_tests": "test-*.py",
    "max_toplevel_sh_tests": "*.sh",
    "max_toplevel_ps1_tests": "test*.ps1",
}


def load_tests_table(root):
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        return tomllib.load(fh).get("tests", {})


def violations(table, tests_dir):
    out = []
    for key, pattern in KINDS.items():
        ceiling = table.get(key)
        if type(ceiling) is not int or ceiling < 0:
            out.append(f"{key}: missing or not a non-negative integer")
            continue
        n = len(glob.glob(os.path.join(tests_dir, pattern)))
        if n > ceiling:
            out.append(f"{key}: {n} files exceed ceiling {ceiling}")
    return out


class FoldCeilings(unittest.TestCase):
    def test_repo_within_ceilings(self):
        self.assertEqual(violations(load_tests_table(ROOT), os.path.join(ROOT, "tests")), [])

    def test_ceilings_declared(self):
        table = load_tests_table(ROOT)
        for key in KINDS:
            self.assertIn(key, table)

    def test_negative_extra_file_trips(self):
        table = {k: 1 for k in KINDS}
        with tempfile.TemporaryDirectory() as d:
            for name in ("test-a.py", "test-b.py"):
                open(os.path.join(d, name), "w").close()
            found = violations(table, d)
        self.assertTrue(any("max_toplevel_py_tests" in v for v in found))

    def test_negative_missing_key_trips(self):
        with tempfile.TemporaryDirectory() as d:
            self.assertEqual(len(violations({}, d)), len(KINDS))


if __name__ == "__main__":
    unittest.main()
