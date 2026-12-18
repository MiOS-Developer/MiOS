#!/usr/bin/env python3
"""task_1966: the unit-security ratchet must judge effective directives, read the roster from mios.toml."""
import os, subprocess, sys, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = '[security.privileged_units]\nmax_exposure_score = 10.0\nunconfined = ["mios-exempt.service"]\n'


def run(units):
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        (t / "usr/share/mios").mkdir(parents=True)
        (t / "usr/share/mios/mios.toml").write_text(TOML)
        d = t / "usr/lib/systemd/system"
        d.mkdir(parents=True)
        for n, body in units.items():
            (d / n).write_text(body)
        env = dict(os.environ, MIOS_DRIFT_ROOT=str(t), PATH="/nonexistent-bin:/usr/bin:/bin")
        env["PATH"] = "/nonexistent"  # no systemd-analyze: static lint only
        r = subprocess.run([sys.executable, str(ROOT / "tools/drift-checks.py"), "unit-security"],
                           env=env, capture_output=True, text=True)
        return r.returncode, r.stdout + r.stderr


def unit(extra):
    return "[Unit]\nDescription=x\n[Service]\nExecStart=/bin/true\n" + extra + "\n"


class T(unittest.TestCase):
    def test_hardened_passes(self):
        rc, out = run({"mios-a.service": unit("NoNewPrivileges=yes\nProtectSystem=strict")})
        self.assertEqual(rc, 0, out)

    def test_unconfined_fails(self):
        rc, out = run({"mios-a.service": unit("")})
        self.assertNotEqual(rc, 0)
        self.assertIn("mios-a.service", out)

    def test_disabling_values_fail(self):
        rc, out = run({"mios-a.service": unit("NoNewPrivileges=no\nProtectSystem=no\nPrivateTmp=no")})
        self.assertNotEqual(rc, 0, out)

    def test_comment_does_not_count(self):
        rc, out = run({"mios-a.service": unit("# NoNewPrivileges=yes")})
        self.assertNotEqual(rc, 0, out)

    def test_roster_exempt_and_oneshot_skipped(self):
        rc, out = run({"mios-exempt.service": unit(""),
                       "mios-b.service": unit("Type=oneshot")})
        self.assertEqual(rc, 0, out)


if __name__ == "__main__":
    unittest.main()
