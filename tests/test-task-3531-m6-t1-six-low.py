#!/usr/bin/env python3
"""task_3531: the legibility ratchet measures tree shape (top-level entries, directories, depth)."""
import os, shutil, subprocess, sys, tempfile, unittest, re

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = os.path.join(ROOT, "tools", "drift-checks.py")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")


def git(cwd, *a):
    subprocess.run(["git", *a], cwd=cwd, check=True, capture_output=True)


def run_ratchet(files, ceilings):
    """Scratch repo holding `files`; the real mios.toml with the three tree ceilings overridden."""
    d = tempfile.mkdtemp(prefix="mios-3531-")
    try:
        git(d, "init", "-q")
        os.makedirs(os.path.join(d, "usr/share/mios"))
        text = open(TOML, encoding="utf-8").read()
        for k, v in ceilings.items():
            text, n = re.subn(r"(?m)^%s\s*=\s*\d+" % k, "%s = %d" % (k, v), text)
            assert n == 1, k
        open(os.path.join(d, "usr/share/mios/mios.toml"), "w").write(text)
        for f in files:
            p = os.path.join(d, f)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            open(p, "w").write("x\n")
        git(d, "add", "-A", "-f")
        env = dict(os.environ, MIOS_DRIFT_ROOT=d, MIOS_BOOTSTRAP_ROOT=d)
        r = subprocess.run([sys.executable, TOOL, "legibility-ratchet"], cwd=d, env=env,
                           capture_output=True, text=True)
        return r.stdout + r.stderr
    finally:
        shutil.rmtree(d, ignore_errors=True)


BASE = ["a/b/f", "c/g"]
OK = {"max_top_level_entries": 3, "max_directories": 6, "max_tree_depth": 3}


class TreeShape(unittest.TestCase):
    def test_ceilings_declared(self):
        t = open(TOML, encoding="utf-8").read()
        for k in OK:
            self.assertRegex(t, r"(?m)^%s\s*=\s*\d+" % k)

    def test_within_ceilings_is_silent(self):
        out = run_ratchet(BASE, {"max_top_level_entries": 3, "max_directories": 6, "max_tree_depth": 3})
        self.assertNotRegex(out, r"top-level entries =|directories =|tree_depth =")
        self.assertIn("directories=", out)

    def test_deeper_dir_fails(self):
        out = run_ratchet(BASE + ["a/b/c/d/e/f"],
                          {"max_top_level_entries": 9, "max_directories": 99, "max_tree_depth": 3})
        self.assertRegex(out, r"tree_depth = 5")

    def test_more_directories_fails(self):
        out = run_ratchet(BASE + ["z/y/x"],
                          {"max_top_level_entries": 9, "max_directories": 5, "max_tree_depth": 9})
        self.assertRegex(out, r"directories = 8")

    def test_more_top_level_fails(self):
        out = run_ratchet(BASE + ["q/f", "r/f"],
                          {"max_top_level_entries": 3, "max_directories": 99, "max_tree_depth": 9})
        self.assertRegex(out, r"top-level entries = 5")


if __name__ == "__main__":
    unittest.main()
