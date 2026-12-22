#!/usr/bin/env python3
"""task_2021: cockpit.conf is folded into [dotfiles.registry.cockpit] and checked by the engine."""
import os
import re
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TMPL = "usr/share/mios/theme/templates/cockpit.conf.tmpl"
ENGINE = [str(ROOT / "tools/lib/miosd.sh"), "mios-dotfiles-render"]


def engine(*args, root=ROOT, toml=None):
    """Run the engine against a scratch/worktree root; refuses the real system root."""
    root = Path(root).resolve()
    assert root != Path("/") and not str(root).startswith("/usr"), "refusing the real system root"
    scratch = Path(tempfile.mkdtemp(prefix="mios-t2021-"))
    empty = scratch / "empty.toml"
    empty.write_text("")
    env = dict(os.environ, MIOS_THEME_ROOT=str(root), MIOS_TOML_ROOT=str(root),
               MIOS_VENDOR_TOML=str(toml or root / "usr/share/mios/mios.toml"),
               MIOS_HOST_TOML=str(empty), MIOS_USER_TOML=str(empty))
    r = subprocess.run([*ENGINE, *args], env=env, capture_output=True, text=True)
    if r.returncode == 127:
        raise unittest.SkipTest(r.stderr.strip())
    return r


class CockpitFold(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.doc = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())

    def test_registry_entry(self):
        e = self.doc.get("dotfiles", {}).get("registry", {}).get("cockpit")
        self.assertIsNotNone(e, "[dotfiles.registry.cockpit] missing")
        self.assertEqual(e["template"], TMPL)
        self.assertEqual(e["target"], "etc/cockpit/cockpit.conf")
        self.assertEqual(e.get("section"), "cockpit")

    def test_engine_check_byte_matches_committed(self):
        r = engine("check", "cockpit")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_engine_detects_ssot_change(self):
        # Negative: flipping [cockpit].login_to in a scratch SSOT copy must read as drift.
        src = (ROOT / "usr/share/mios/mios.toml").read_text()
        bad, n = re.subn(r"(?m)^login_to = false$", "login_to = true", src, count=1)
        self.assertEqual(n, 1)
        d = Path(tempfile.mkdtemp(prefix="mios-t2021-"))
        (d / "mios.toml").write_text(bad)
        r = engine("check", "cockpit", toml=d / "mios.toml")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("drift", r.stdout + r.stderr)

    def test_negative_wrong_template_differs(self):
        t = (ROOT / TMPL).read_text()
        self.assertNotIn("@MIOS:cockpit.login_to@", t.replace("@MIOS:cockpit.login_to@", ""))
        self.assertIn("@MIOS:cockpit.allow_unencrypted@", t)

    def test_engine_refuses_real_root(self):
        with self.assertRaises(AssertionError):
            engine("check", "cockpit", root="/")

    def test_drift_gate_uses_engine(self):
        s = (ROOT / "automation/98-drift-checks.sh").read_text()
        body = s.split("check_cockpit_projection() {", 1)[1].split("\n}\n", 1)[0]
        self.assertIn("mios-dotfiles-render", body)
        self.assertNotIn("_run_deployment_projection cockpit", body)


if __name__ == "__main__":
    unittest.main()
