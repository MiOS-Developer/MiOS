#!/usr/bin/env python3
# AI-hint: task_2439 snapshot tool: isolated worktree stays fixed while the live tree changes.
import os, subprocess, tempfile, unittest, shutil
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = os.path.join(ROOT, "tools", "mios-verify-snapshot")

def sh(*a, cwd=None, env=None, check=True):
    return subprocess.run(a, cwd=cwd, env=env, capture_output=True, text=True, check=check)

class T(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix="mios-t2439-")
        self.repo = os.path.join(self.d, "r")
        os.mkdir(self.repo)
        for c in (["init", "-q"], ["config", "user.email", "t@x"], ["config", "user.name", "t"]):
            sh("git", "-C", self.repo, *c)
        open(os.path.join(self.repo, "f"), "w").write("one\n")
        sh("git", "-C", self.repo, "add", "f")
        sh("git", "-C", self.repo, "commit", "-qm", "c1")
        self.env = dict(os.environ, MIOS_VERIFY_REPO=self.repo, MIOS_VERIFY_ROOT=os.path.join(self.d, "snap"))
    def tearDown(self):
        shutil.rmtree(self.d, ignore_errors=True)

    def test_snapshot_ignores_live_edits(self):
        self.assertTrue(os.access(TOOL, os.X_OK))
        s = sh(TOOL, "create", "HEAD", env=self.env).stdout.strip()
        self.assertTrue(s.startswith(self.env["MIOS_VERIFY_ROOT"]))
        open(os.path.join(self.repo, "f"), "w").write("two\n")  # live tree moves
        sh("git", "-C", self.repo, "commit", "-qam", "c2")
        self.assertEqual(open(os.path.join(s, "f")).read(), "one\n")
        self.assertIn(s, sh(TOOL, "list", env=self.env).stdout)
        sh(TOOL, "remove", s, env=self.env)
        self.assertFalse(os.path.exists(s))

    def test_unknown_ref_fails(self):
        r = sh(TOOL, "create", "nope", env=self.env, check=False)
        self.assertEqual(r.returncode, 2)
        self.assertFalse(os.path.exists(self.env["MIOS_VERIFY_ROOT"]))

    def test_remove_refuses_outside_root(self):
        r = sh(TOOL, "remove", self.repo, env=self.env, check=False)
        self.assertEqual(r.returncode, 2)
        self.assertTrue(os.path.isdir(self.repo))

    def test_toml_declares_section(self):
        import tomllib
        c = tomllib.load(open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb"))
        self.assertIn("root", c["verify_snapshot"])

if __name__ == "__main__":
    unittest.main()
