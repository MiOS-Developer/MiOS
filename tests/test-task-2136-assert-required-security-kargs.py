#!/usr/bin/env python3
"""task_2136: 76-uki-render.sh must fail when a required security karg is absent."""
import os, subprocess, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "automation" / "76-uki-render.sh"
TOML = ROOT / "usr" / "share" / "mios" / "mios.toml"
GOOD = "quiet slab_nomerge module.sig_enforce=1 lockdown=integrity enforcing=1 page_poison=1\n"


def run(cmdline):
    with tempfile.TemporaryDirectory() as d:
        f = Path(d) / "cmdline"
        f.write_text(cmdline)
        env = dict(os.environ, MIOS_UKI_VERIFY_ONLY=str(f))
        return subprocess.run(["bash", str(SCRIPT)], env=env, capture_output=True, text=True)


class T(unittest.TestCase):
    def test_ssot_defines_required_set(self):
        req = tomllib.loads(TOML.read_text())["security"]["kargs"]["required"]
        self.assertIn("enforcing=1", req)
        self.assertTrue(any(t.startswith("lockdown") for t in req))

    def test_ssot_required_set_is_used(self):
        r = run(GOOD)
        self.assertIn("module.sig_enforce=1", r.stdout + r.stderr)
        self.assertNotEqual(run(GOOD.replace("module.sig_enforce=1 ", "")).returncode, 0)

    def test_good_passes(self):
        r = run(GOOD)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_missing_enforcing_fails(self):
        r = run(GOOD.replace("enforcing=1 ", ""))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("enforcing=1", r.stdout + r.stderr)

    def test_enforcing_zero_fails(self):
        self.assertNotEqual(run(GOOD.replace("enforcing=1", "enforcing=0")).returncode, 0)

    def test_missing_lockdown_fails(self):
        self.assertNotEqual(run(GOOD.replace("lockdown=integrity ", "")).returncode, 0)

    def test_substring_token_does_not_satisfy(self):
        self.assertNotEqual(run(GOOD.replace("enforcing=1", "xenforcing=1")).returncode, 0)

    def test_tracked_cmdline_has_required(self):
        r = run((ROOT / "usr/lib/kernel/cmdline").read_text())
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
