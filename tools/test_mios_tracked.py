#!/usr/bin/env python3
# AI-hint: Tests of mios_tracked.py: a dead git and an empty listing raise, and the walk leaves out build output and nested checkouts.
# AI-related: tools/mios_tracked.py
import os
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mios_tracked as mt  # noqa: E402


class Tracked(unittest.TestCase):
    def setUp(self):
        made = tempfile.TemporaryDirectory()
        self.addCleanup(made.cleanup)
        self.root = made.name

    def put(self, *paths):
        for path in paths:
            path = os.path.join(self.root, path)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            open(path, "w").close()

    def test_only_what_git_lists(self):
        with self.assertRaisesRegex(mt.GitUnavailable, "git ls-files failed"):
            mt.tracked(self.root)
        subprocess.run(["git", "init", "-q", self.root], check=True)
        with self.assertRaisesRegex(mt.GitUnavailable, "listed no tracked file"):
            mt.tracked(self.root)
        self.put("a.txt", "b/c.py", "new.txt")
        subprocess.run(["git", "-C", self.root, "add", "a.txt", "b"], check=True)
        self.assertEqual(mt.tracked(self.root), ["a.txt", "b/c.py"])
        self.assertEqual(mt.tracked(self.root, "*.py"), ["b/c.py"])

    def test_the_walk_prunes(self):
        self.put("a.txt", "src/b.py", "target/debug/x", "nested/.git/HEAD", "nested/y.py", "skip/z", ".hid/q")
        seen = lambda **how: [os.path.relpath(os.path.join(at, name), self.root)
                              for at, names in mt.walk_tree(self.root, **how) for name in names]
        self.assertEqual(seen(), ["a.txt", ".hid/q", "skip/z", "src/b.py"])
        self.assertEqual(seen(extra_skip=("skip",), skip_dotfiles=True), ["a.txt", "src/b.py"])


if __name__ == "__main__":
    unittest.main()
