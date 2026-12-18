#!/usr/bin/env python3
# AI-hint: Task 3795: the Portal spec writer's git_dirty probe keeps a private, refreshed index so a stat-stale tree is hashed once.
"""Scratch repo with every tracked file touched (stat-stale), a clean filter counting content reads."""
import os, subprocess, sys, tempfile, time, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "usr/lib/mios/agent-pipe"))
from mios_pipe import portal_spec  # noqa: E402

ENV = {"PATH": "/usr/bin:/bin", "HOME": "/nonexistent", "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1",
       "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}


def git(repo, *a):
    subprocess.run(["git", "-C", repo, *a], check=True, capture_output=True, env=ENV)


class PrivateIndex(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.repo = os.path.join(self.tmp.name, "repo")
        self.idx = os.path.join(self.tmp.name, "idx")
        self.marker = os.path.join(self.tmp.name, "reads")
        os.mkdir(self.repo)
        git(self.repo, "init", "-q")
        for i in range(5):
            with open(os.path.join(self.repo, f"f{i}"), "w") as fh:
                fh.write(f"content {i}\n")
        git(self.repo, "add", ".")
        git(self.repo, "commit", "-qm", "x")
        # every clean-filter run appends a line: one run per file whose content git re-reads
        filt = f"sh -c 'echo r >> {self.marker}; cat'"
        git(self.repo, "config", "filter.cnt.clean", filt)
        with open(os.path.join(self.repo, ".git/info/attributes"), "w") as fh:
            fh.write("* filter=cnt\n")
        self.stale()

    def tearDown(self):
        self.tmp.cleanup()

    def stale(self):
        for i in range(5):
            os.utime(os.path.join(self.repo, f"f{i}"), (time.time(), time.time() - 3600 - i))
        if os.path.exists(self.marker):
            os.unlink(self.marker)

    def reads(self):
        try:
            with open(self.marker) as fh:
                return len(fh.read().split())
        except OSError:
            return 0

    def run_probe(self, index_dir):
        # the filter config is repo-local; the probe must still run with it, as it does in production
        return portal_spec._git_dirty(self.repo, 30, index_dir)

    def test_second_run_does_not_reread(self):
        self.assertEqual(self.run_probe(self.idx), 0)
        self.assertGreater(self.reads(), 0)
        os.unlink(self.marker)
        self.assertEqual(self.run_probe(self.idx), 0)
        self.assertEqual(self.reads(), 0)
        self.assertEqual(oct(os.stat(self.idx).st_mode & 0o777), "0o700")

    def test_negative_shared_index_rereads(self):
        self.run_probe(None)
        first = self.reads()
        os.unlink(self.marker)
        self.run_probe(None)
        self.assertEqual(self.reads(), first)
        self.assertGreater(first, 0)

    def test_dirty_unchanged_and_reseed(self):
        self.run_probe(self.idx)
        with open(os.path.join(self.repo, "f1"), "w") as fh:
            fh.write("changed\n")
        self.assertEqual(self.run_probe(self.idx), 1)
        git(self.repo, "commit", "-qam", "y")  # .git/index changes: private copy re-seeds
        self.assertEqual(self.run_probe(self.idx), 0)

    def test_unsafe_directory_falls_back(self):
        os.mkdir(self.idx, 0o755)
        self.assertEqual(self.run_probe(self.idx), 0)
        self.assertFalse(os.path.exists(os.path.join(self.idx, "index")))

    def test_cfg_validates_index_dir(self):
        self.assertIn("index_dir", portal_spec._PINNED)


if __name__ == "__main__":
    unittest.main()
