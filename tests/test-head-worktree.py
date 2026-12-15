#!/usr/bin/env python3
import os
from pathlib import Path
import sys
import subprocess
import tempfile
import unittest
from unittest.mock import patch
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "usr" / "lib" / "mios"))
import mios_worker_launch as launcher


class WorktreeWitnessTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name) / "owned"
        self.root.mkdir()
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        subprocess.run(["git", "-C", str(self.root), "-c", "user.name=MiOS test",
                        "-c", "user.email=test@example.invalid", "commit", "-q",
                        "--allow-empty", "-m", "fixture"], check=True)
        self.ui = {"pane": "%1"}

    def test_unowned_launcher_cwd_uses_real_mcp_git_root(self):
        with patch.object(launcher, "_tmux", return_value="/"), \
                patch.object(os, "getcwd", return_value=str(self.root)):
            self.assertEqual(launcher._verified_head_worktree(self.ui), str(self.root))

    def test_owned_pane_git_root_takes_precedence(self):
        with patch.object(launcher, "_tmux", return_value=str(self.root)), \
                patch.object(os, "getcwd", side_effect=AssertionError):
            self.assertEqual(launcher._verified_head_worktree(self.ui), str(self.root))

    def test_unowned_child_fails_closed(self):
        with patch.object(launcher, "_tmux", return_value="/"), \
                patch.object(os, "getcwd", return_value="/"):
            with self.assertRaisesRegex(launcher.Blocked, "invalid_worktree_owner"):
                launcher._verified_head_worktree(self.ui)

    def test_missing_pane_directory_cannot_select_different_root(self):
        with patch.object(launcher, "_tmux", return_value=str(self.root / "missing")), \
                patch.object(os, "getcwd", side_effect=AssertionError):
            with self.assertRaisesRegex(launcher.Blocked, "invalid_worktree"):
                launcher._verified_head_worktree(self.ui)

    def test_generation_head_id_is_unique_and_valid(self):
        h1 = launcher._generation_head_id("head-mios-4ae60", "abcdef0123456789")
        h2 = launcher._generation_head_id("head-mios-4ae60", "9876543210fedcba")
        self.assertEqual(h1, "head-mios-4ae60-abcdef01")
        self.assertNotEqual(h1, h2)
        self.assertRegex(h1, launcher.ID)


if __name__ == "__main__":
    unittest.main()
