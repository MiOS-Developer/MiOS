#!/usr/bin/env python3
"""task 2114: check_no_tailnet_ip_literal reds a stray 100.64.0.0/10 literal."""
import os, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "automation" / "98-drift-checks.sh"
SSOT_IP = "100.64.7.7"


def run(files, ssot_ip=SSOT_IP, allow='["100.100.100.100"]'):
    with tempfile.TemporaryDirectory() as d:
        d = Path(d)
        (d / "usr/share/mios").mkdir(parents=True)
        (d / "usr/share/mios/mios.toml").write_text(
            f'[network]\nwin_tailscale_ip = "{ssot_ip}"\ntailnet_literal_allow = {allow}\n')
        for rel, text in files.items():
            p = d / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(text)
        env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(d), MIOS_TOML_ROOT=str(d))
        r = subprocess.run(["bash", str(SCRIPT), "check_no_tailnet_ip_literal"],
                           env=env, capture_output=True, text=True, timeout=120)
        return r.returncode, r.stdout + r.stderr


class TailnetLiteral(unittest.TestCase):
    def test_stray_literal_reds(self):
        rc, out = run({"usr/libexec/x.sh": "ip=100.79.3.50\n"})
        self.assertEqual(rc, 1, out)
        self.assertIn("100.79.3.50", out)

    def test_ssot_value_and_allowlist_pass(self):
        rc, out = run({"usr/libexec/x.sh": f"a={SSOT_IP}\nb=100.100.100.100\n"})
        self.assertEqual(rc, 0, out)

    def test_cidr_noncgnat_and_tests_pass(self):
        rc, out = run({"usr/libexec/x.sh": "n=100.64.0.0/10\nm=100.128.0.1\nv=1100.64.0.5\n",
                       "usr/libexec/test_x.py": "ip='100.64.9.9'\n"})
        self.assertEqual(rc, 0, out)

    def test_real_tree_green(self):
        r = subprocess.run(["bash", str(SCRIPT), "check_no_tailnet_ip_literal"],
                           cwd=ROOT, capture_output=True, text=True, timeout=300)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
