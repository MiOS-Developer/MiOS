#!/usr/bin/env python3
"""task 2111: check_no_bare_port_literals derives its banned lane ports from mios.toml."""
import os, re, subprocess, sys, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")
SCAN = ["usr/lib/mios/agent-pipe", "usr/libexec/mios", "usr/bin", "usr/lib/systemd/system"]


def run_check(toml_text, files):
    with tempfile.TemporaryDirectory() as td:
        for d in SCAN:
            os.makedirs(os.path.join(td, d))
        for i in range(110):
            with open(os.path.join(td, "usr/bin", "f%d.sh" % i), "w") as fh:
                fh.write("echo ok\n")
        for rel, body in files.items():
            with open(os.path.join(td, rel), "w") as fh:
                fh.write(body)
        os.makedirs(os.path.join(td, "usr/share/mios"))
        with open(os.path.join(td, "usr/share/mios/mios.toml"), "w") as fh:
            fh.write(toml_text)
        p = subprocess.run([sys.executable, os.path.join(ROOT, "tools/drift-checks.py"), "no-bare-port-literals"],
                           env=dict(os.environ, MIOS_DRIFT_ROOT=td), capture_output=True, text=True)
        return p.returncode, p.stderr + p.stdout


def small_toml(igpu=11436, win=11450, keys='["win_llm_light", "igpu"]'):
    return ("[ports]\nigpu = %d\nwin_llm_light = %d\n[docs]\nbare_port_lane_keys = %s\n"
            "bare_port_extra_banned = [11441, 11434]\n" % (igpu, win, keys))


class BarePortDerivation(unittest.TestCase):
    def test_igpu_port_now_banned(self):
        rc, out = run_check(small_toml(), {"usr/bin/x.sh": "curl http://127.0.0.1:11436/v1\n"})
        self.assertEqual(rc, 1, out)
        self.assertIn("11436", out)

    def test_ban_moves_with_the_lane(self):
        rc, out = run_check(small_toml(igpu=12999), {"usr/bin/x.sh": "curl http://h:12999/v1\n"})
        self.assertEqual(rc, 1, out)
        rc, out = run_check(small_toml(igpu=12999), {"usr/bin/x.sh": "curl http://h:11436/v1\n"})
        self.assertEqual(rc, 0, out)

    def test_extra_retired_still_banned_and_clean_tree_passes(self):
        rc, out = run_check(small_toml(), {"usr/bin/x.sh": "P=11441\n"})
        self.assertEqual(rc, 1, out)
        rc, out = run_check(small_toml(), {})
        self.assertEqual(rc, 0, out)

    def test_missing_ssot_key_fails_closed(self):
        rc, out = run_check(small_toml(keys='["no_such_lane"]'), {})
        self.assertEqual(rc, 1, out)

    def test_real_ssot_declares_lane_keys(self):
        s = open(TOML, encoding="utf-8").read()
        m = re.search(r'^bare_port_lane_keys\s*=\s*\[(.*?)\]', s, re.M)
        self.assertIsNotNone(m)
        self.assertIn('"igpu"', m.group(1))


if __name__ == "__main__":
    unittest.main()
