#!/usr/bin/env python3
"""task_1657: check_libexec_bash_ratchet passes at baseline, fails on growth or a lowered ceiling."""
import os, re, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CHECK = "check_libexec_bash_ratchet"


def run(root):
    env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=root, MIOS_TOML_ROOT=root)
    return subprocess.run(["bash", os.path.join(root, "automation/98-drift-checks.sh"), CHECK],
                          capture_output=True, text=True, env=env, cwd=root)


def copy_tree():
    d = tempfile.mkdtemp(prefix="mios-bash-ratchet-")
    for rel in ("automation", "usr/libexec/mios", "usr/share/mios", "usr/lib/mios"):
        src = os.path.join(ROOT, rel)
        if os.path.isdir(src):
            shutil.copytree(src, os.path.join(d, rel), symlinks=True)
    return d


class T(unittest.TestCase):
    def test_baseline_passes(self):
        r = run(ROOT)
        print(r.stdout + r.stderr)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertRegex(r.stdout, r"\d+ of ceiling \d+ \(\d+ remaining\)")

    def test_planted_tool_fails(self):
        d = copy_tree()
        try:
            p = os.path.join(d, "usr/libexec/mios/zz-planted")
            open(p, "w").write("#!/bin/bash\necho x\n")
            os.chmod(p, 0o755)
            r = run(d)
            print(r.stdout + r.stderr)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("libexec_bash_ceiling", r.stderr)
        finally:
            shutil.rmtree(d)

    def test_lowered_ceiling_fails(self):
        d = copy_tree()
        try:
            t = os.path.join(d, "usr/share/mios/mios.toml")
            s = open(t).read()
            s, n = re.subn(r"(?m)^libexec_bash_ceiling = \d+", "libexec_bash_ceiling = 1", s)
            self.assertEqual(n, 1)
            open(t, "w").write(s)
            r = run(d)
            print(r.stdout + r.stderr)
            self.assertNotEqual(r.returncode, 0)
        finally:
            shutil.rmtree(d)


if __name__ == "__main__":
    unittest.main()
