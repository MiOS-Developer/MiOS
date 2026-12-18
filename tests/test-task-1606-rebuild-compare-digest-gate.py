#!/usr/bin/env python3
"""task_1606: rebuild-and-compare gate names the first divergent path."""
import os, subprocess, sys, tempfile, time, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = os.path.join(ROOT, "tools", "mios-repro-compare.py")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")


def run(a, b):
    return subprocess.run([sys.executable, TOOL, a, b, "--toml", TOML], capture_output=True, text=True)


def tree(base, name, stamp=None):
    r = os.path.join(base, name)
    os.makedirs(os.path.join(r, "usr/bin"))
    os.makedirs(os.path.join(r, "var/log"))
    for p, c in (("usr/bin/a", "x"), ("usr/bin/z", "y"), ("var/log/b.log", name)):
        fp = os.path.join(r, p)
        open(fp, "w").write(c)
        os.utime(fp, (1_700_000_000, 1_700_000_000))
    os.symlink("a", os.path.join(r, "usr/bin/l"))
    os.utime(os.path.join(r, "usr/bin/l"), (1_700_000_000, 1_700_000_000), follow_symlinks=False)
    for d in ("usr/bin", "usr", "var/log", "var", ""):
        os.utime(os.path.join(r, d), (1_700_000_000, 1_700_000_000))
    return r


class Gate(unittest.TestCase):
    def setUp(self):
        self.t = tempfile.TemporaryDirectory()
        self.a, self.b = tree(self.t.name, "A"), tree(self.t.name, "B")

    def tearDown(self):
        self.t.cleanup()

    def test_ssot_documents_scheduled_job(self):
        with open(TOML, "rb") as f:
            g = tomllib.load(f)["repro_gate"]
        self.assertNotIn("push", g["trigger"])
        self.assertIn("schedule", g["trigger"])

    def test_clean_passes_ignoring_declared_paths(self):
        r = run(self.a, self.b)  # var/log/b.log differs but is ignored by SSOT
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_injected_wallclock_file_named(self):
        open(os.path.join(self.b, "usr/bin/stamp"), "w").write(str(time.time()))
        r = run(self.a, self.b)
        self.assertEqual(r.returncode, 1)
        self.assertIn("/usr/bin/stamp", r.stdout)
        self.assertIn("only in second build", r.stdout)

    def test_first_path_reported_and_content_diff(self):
        open(os.path.join(self.b, "usr/bin/z"), "w").write("changed")
        open(os.path.join(self.b, "usr/bin/a"), "w").write("changed")
        r = run(self.a, self.b)
        self.assertIn("/usr/bin/a ", r.stdout)
        self.assertNotIn("/usr/bin/z", r.stdout)
        self.assertIn("content", r.stdout)

    def test_mtime_only_divergence(self):
        os.utime(os.path.join(self.b, "usr/bin/a"), (1_800_000_000, 1_800_000_000))
        r = run(self.a, self.b)
        self.assertEqual(r.returncode, 1)
        self.assertIn("mtime", r.stdout)

    def test_bad_usage(self):
        self.assertEqual(run(self.a, "/nonexistent-x").returncode, 2)


if __name__ == "__main__":
    unittest.main()
