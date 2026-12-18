#!/usr/bin/env python3
# AI-hint: Task 3586 -- the gateway/wallpaper/Rust e2e suite is registered in a [ci] tier, visible to the coverage check, and free of the retired oracle paths.
# AI-related: tests/test-gateway-wallpaper-rust-e2e.py, tools/ci-suites.py, usr/share/mios/mios.toml
"""Two-sided checks for the task 3586 registration and de-staling."""
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SUITE = "tests/test-gateway-wallpaper-rust-e2e.py"
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")


def _check(root, toml_text=None):
    env = dict(os.environ, MIOS_DRIFT_ROOT=root)
    return subprocess.run([sys.executable, os.path.join(ROOT, "tools/ci-suites.py"), "--check"],
                          capture_output=True, text=True, cwd=root, env=env)


def _scratch_repo(tier_entries):
    d = tempfile.mkdtemp(prefix="mios-3586-")
    os.makedirs(os.path.join(d, "usr/share/mios"))
    os.makedirs(os.path.join(d, "tests"))
    entries = ", ".join(f'"{e}"' for e in tier_entries)
    with open(os.path.join(d, "usr/share/mios/mios.toml"), "w") as fh:
        fh.write(f"[ci.tiers]\nunit = [{entries}]\n[ci.exempt]\n")
    with open(os.path.join(d, SUITE), "w") as fh:
        fh.write("#!/usr/bin/env python3\n")
    for cmd in (["init", "-q"], ["add", "-A"]):
        subprocess.run(["git", "-C", d] + cmd, check=True, capture_output=True)
    return d


class Registration(unittest.TestCase):
    def test_suite_listed_in_a_tier(self):
        with open(TOML, "rb") as fh:
            tiers = tomllib.load(fh)["ci"]["tiers"]
        self.assertIn(SUITE, [x for t in tiers.values() for x in t])

    def test_suite_file_exists_under_covered_glob(self):
        self.assertTrue(os.path.isfile(os.path.join(ROOT, SUITE)))
        self.assertFalse(os.path.exists(os.path.join(ROOT, "tests/test_gateway_wallpaper_rust_e2e.py")))

    def test_listed_suite_not_reported(self):
        d = _scratch_repo([SUITE])
        try:
            proc = _check(d)
            self.assertNotIn("test-gateway-wallpaper-rust-e2e", proc.stdout + proc.stderr)
        finally:
            shutil.rmtree(d)

    def test_dropped_suite_reported(self):
        d = _scratch_repo([])
        try:
            proc = _check(d)
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("test-gateway-wallpaper-rust-e2e", proc.stdout + proc.stderr)
        finally:
            shutil.rmtree(d)


class Destaled(unittest.TestCase):
    def setUp(self):
        with open(os.path.join(ROOT, SUITE), encoding="utf-8") as fh:
            self.text = fh.read()

    def test_no_retired_python_oracle_invocation(self):
        self.assertNotIn("[sys.executable, _LINT_ORACLE", self.text)

    def test_no_split_service_core_modules(self):
        for gone in ("ssot.rs", "socket.rs", "process.rs"):
            self.assertNotIn(f'"src", "{gone}"', self.text)
            self.assertFalse(os.path.exists(os.path.join(ROOT, "tools/native/mios-service-core/src", gone)))
        self.assertTrue(os.path.isfile(os.path.join(ROOT, "tools/native/mios-service-core/src/lib.rs")))


if __name__ == "__main__":
    unittest.main()
