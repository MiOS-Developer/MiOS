#!/usr/bin/env python3
"""task_3436: dnf runs with SYSTEMD_OFFLINE=1 when no systemd manager is reachable."""
import os, subprocess, tempfile, unittest, re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PKG = ROOT / "automation/lib/packages.sh"
TOML = ROOT / "usr/share/mios/mios.toml"


def run_dnf(mode, probe_exists, preset=None):
    """Run _dnf_retry_exec with a stub 'dnf' that prints SYSTEMD_OFFLINE; return its output."""
    with tempfile.TemporaryDirectory() as d:
        d = Path(d)
        toml = d / "mios.toml"
        toml.write_text('[build.dnf]\nsystemd_offline = "%s"\n' % mode if mode else "")
        probe = d / "run-systemd-system"
        if probe_exists:
            probe.mkdir()
        env = {k: v for k, v in os.environ.items() if k != "SYSTEMD_OFFLINE"}
        env.update(MIOS_TOML=str(toml), MIOS_SYSTEMD_PROBE=str(probe), HOME=str(d))
        if preset is not None:
            env["SYSTEMD_OFFLINE"] = preset
        script = ('source "%s" >/dev/null 2>&1; '
                  'stub() { echo "OFFLINE=[${SYSTEMD_OFFLINE-unset}]"; }; _dnf_retry_exec stub' % PKG)
        r = subprocess.run(["bash", "-c", script], env=env, capture_output=True, text=True)
        return r.stdout.strip()


class DnfSystemdOffline(unittest.TestCase):
    def test_auto_without_manager_sets_offline(self):
        self.assertEqual(run_dnf("auto", False), "OFFLINE=[1]")

    def test_default_without_table_sets_offline(self):
        self.assertEqual(run_dnf(None, False), "OFFLINE=[1]")

    def test_auto_with_manager_leaves_env(self):  # negative: reachable manager untouched
        self.assertEqual(run_dnf("auto", True), "OFFLINE=[unset]")

    def test_never_leaves_env(self):  # negative
        self.assertEqual(run_dnf("never", False), "OFFLINE=[unset]")

    def test_always_forces_offline(self):
        self.assertEqual(run_dnf("always", True), "OFFLINE=[1]")

    def test_does_not_leak_to_caller(self):
        with tempfile.TemporaryDirectory() as d:
            env = dict(os.environ, MIOS_TOML="/nonexistent", HOME=d, MIOS_SYSTEMD_PROBE=d + "/x")
            env.pop("SYSTEMD_OFFLINE", None)
            s = 'source "%s" >/dev/null 2>&1; _dnf_retry_exec true; echo "[${SYSTEMD_OFFLINE-unset}]"' % PKG
            r = subprocess.run(["bash", "-c", s], env=env, capture_output=True, text=True)
            self.assertEqual(r.stdout.strip(), "[unset]")

    def test_ssot_declares_table(self):
        t = TOML.read_text()
        m = re.search(r'^\[build\.dnf\]\n(.*?)(?=^\[)', t, re.S | re.M)
        self.assertIsNotNone(m, "[build.dnf] missing from mios.toml")
        self.assertIn('systemd_offline = "auto"', m.group(1))


if __name__ == "__main__":
    unittest.main()
