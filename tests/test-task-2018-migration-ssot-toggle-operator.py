#!/usr/bin/env python3
"""task 2018: [migration] use_rust_projector toggle routes mios-dotfiles-render to the Rust projector."""
import os, subprocess, sys, tempfile, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SCRIPT = os.path.join(ROOT, "usr/libexec/mios/mios-dotfiles-render")
sys.path.insert(0, os.path.join(ROOT, "usr/lib/mios"))


def run(env_extra, args):
    d = tempfile.mkdtemp()
    stub = os.path.join(d, "fake-projector")
    with open(stub, "w") as f:
        f.write('#!/bin/sh\necho "ROUTED $*"\n')
    os.chmod(stub, 0o755)
    env = dict(os.environ, MIOS_PROJECTOR=stub, MIOS_THEME_ROOT=ROOT, PYTHONPATH=os.path.join(ROOT, "usr/lib/mios"))
    env.pop("MIOS_USE_RUST_PROJECTOR", None)
    env.update(env_extra)
    return subprocess.run([sys.executable, SCRIPT] + args, env=env, capture_output=True, text=True)


class T(unittest.TestCase):
    def test_ssot_block_typed(self):
        import tomllib
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            m = tomllib.load(f)["migration"]
        self.assertIs(m["use_rust_projector"], False)
        self.assertEqual(m["rust_surfaces"], [])
        from mios_tools.models import Migration
        self.assertIn("use_rust_projector", Migration.model_fields)
        self.assertIn("rust_surfaces", Migration.model_fields)

    def test_on_routes(self):
        r = run({"MIOS_USE_RUST_PROJECTOR": "1"}, ["check", "btop"])
        self.assertEqual(r.stdout.strip(), "ROUTED dotfiles check btop")

    def test_off_does_not_route(self):
        r = run({"MIOS_USE_RUST_PROJECTOR": "0"}, ["bogus-cmd"])
        self.assertNotIn("ROUTED", r.stdout)
        self.assertEqual(r.returncode, 2)

    def test_default_off_does_not_route(self):
        r = run({}, ["bogus-cmd"])
        self.assertNotIn("ROUTED", r.stdout)

    def test_missing_binary_degrades_open(self):
        r = run({"MIOS_USE_RUST_PROJECTOR": "1", "MIOS_PROJECTOR": "/nonexistent/miosd"}, ["bogus-cmd"])
        self.assertNotIn("ROUTED", r.stdout)
        self.assertIn("using the Python path", r.stderr)
        self.assertEqual(r.returncode, 2)


if __name__ == "__main__":
    unittest.main()
