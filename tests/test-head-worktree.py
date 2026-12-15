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


    def test_ensure_head_worktree_from_root_generates_owned_git_worktree(self):
        fake_home = Path(self.temp.name) / "home"
        fake_home.mkdir()
        wt, rev, created = launcher.ensure_head_worktree(
            "agy", data={"workspace": {"root": str(self.temp.name), "primary": "owned"}},
            cwd="/", home=str(fake_home),
        )
        self.assertTrue(created)
        self.assertNotEqual(wt, str(self.root))
        self.assertTrue(wt.startswith(str(fake_home / "wt" / "mios-workspaces")))
        wt_rev, wt_common = launcher.worktree_identity(wt)
        root_rev, root_common = launcher.worktree_identity(str(self.root))
        self.assertEqual(wt_rev, rev)
        self.assertEqual(wt_rev, root_rev)
        self.assertEqual(wt_common, root_common)
        # Spawning a worker worktree from the generated head worktree shares common dir & revision
        worker_wt = launcher.ensure_worker_worktree(wt, "worker-1", rev, home=str(fake_home))
        self.assertNotEqual(worker_wt, wt)
        w_rev, w_common = launcher.worktree_identity(worker_wt)
        self.assertEqual(w_rev, rev)
        self.assertEqual(w_common, root_common)

    def test_ensure_head_worktree_preserves_existing_owned_repo(self):
        wt, rev, created = launcher.ensure_head_worktree("agy", cwd=str(self.root), home=self.temp.name)
        self.assertFalse(created)
        self.assertEqual(wt, str(self.root))
        self.assertTrue(len(rev) == 40)

    def test_non_git_owned_pane_falls_back_to_real_mcp_git_root(self):
        non_git = Path(self.temp.name) / "plain-home"
        non_git.mkdir()
        with patch.object(launcher, "_tmux", return_value=str(non_git)),                 patch.object(os, "getcwd", return_value=str(self.root)):
            self.assertEqual(launcher._verified_head_worktree(self.ui), str(self.root))


    def test_worker_window_allowed_for_head_managed_compact_session_only(self):
        row = {"window": "@1", "head_pane": "%1"}
        self.assertTrue(launcher._worker_window_allowed({"window": "@1", "session": "mios"}, row))
        self.assertTrue(launcher._worker_window_allowed({"window": "@5", "session": "mios-workspace-1"}, row))
        self.assertFalse(launcher._worker_window_allowed({"window": "@5", "session": "mios-workspace-2"}, row))
        self.assertFalse(launcher._worker_window_allowed({"window": "@5", "session": "tmux-os"}, row))


if __name__ == "__main__":
    unittest.main()
