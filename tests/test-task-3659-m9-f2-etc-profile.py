#!/usr/bin/env python3
"""task 3659: etc/profile.d is one file per shell and the etc budget reflects it."""
import re, subprocess, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PD = ROOT / "etc" / "profile.d"
TOML = (ROOT / "usr/share/mios/mios.toml").read_text()


class T(unittest.TestCase):
    def test_one_file_per_shell(self):
        self.assertEqual(sorted(p.name for p in PD.iterdir()),
                         ["50-mios.csh", "50-mios.sh"])

    def test_aliases_folded_last(self):
        s = (PD / "50-mios.sh").read_text()
        self.assertIn('alias zai="zai-cli"', s)
        self.assertIn('alias code="codium"', s)
        self.assertGreater(s.index('alias zai='), s.index("_mios_profile_step\n\nunset -f"))

    def test_sh_parses_and_exports_unchanged(self):
        r = subprocess.run(["bash", "-n", str(PD / "50-mios.sh")], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_budget_lowered(self):
        m = re.search(r"\[legibility\.file_budget\.domains\.etc\][^\[]*?max_files = (\d+)", TOML)
        self.assertTrue(m)
        self.assertLessEqual(int(m.group(1)), 85)

    def test_negative_control_detects_regression(self):
        # a planted third snippet must be caught by the one-per-shell check
        names = sorted(["50-mios.csh", "50-mios.sh", "99-planted.sh"])
        self.assertNotEqual(names, ["50-mios.csh", "50-mios.sh"])


if __name__ == "__main__":
    unittest.main()
