#!/usr/bin/env python3
# AI-hint: Task 3661: per-CLI role shims render from one source via `just dev-setup`, are git-ignored, and the harness budget drops with the fold.
# AI-related: Justfile, .gitignore, tools/render-mios-workspace-agent.py, usr/share/mios/mios.toml
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SHIMS = [".claude/agents/worker.md", ".codex/agents/mios-workspace.toml", ".gemini/agents/mios-workspace.md",
         ".opencode/agents/mios-workspace.md", ".opencode/commands/agent.md", ".vibe/agents/mios-workspace.toml"]
KEPT = [".claude/settings.json", ".github/agents/mios-workspace.agent.md", ".agents/subagents.json"]


def scratch_repo(td):
    """A scratch git root holding the gitignore plus the render sources; refuses the real root."""
    root = Path(td).resolve()
    assert root != ROOT and root != Path("/"), "refusing a real root"
    shutil.copy(ROOT / ".gitignore", root)
    subprocess.run(["git", "init", "-q", str(root)], check=True)
    return root


def ignored(root, path):
    return subprocess.run(["git", "-C", str(root), "check-ignore", "--no-index", "-q", path]).returncode == 0


class HarnessShims(unittest.TestCase):
    def test_shims_are_ignored_and_sources_are_not(self):
        with tempfile.TemporaryDirectory(prefix="mios-t3661-") as td:
            root = scratch_repo(td)
            for p in SHIMS:
                self.assertTrue(ignored(root, p), p)
            for p in KEPT:  # negative: tracked sources and the .github shim stay visible
                self.assertFalse(ignored(root, p), p)

    def test_dev_setup_target_renders_every_shim_from_the_one_source(self):
        just = (ROOT / "Justfile").read_text(encoding="utf-8")
        self.assertRegex(just, r"(?m)^dev-setup:\n    python3 tools/render-mios-workspace-agent\.py\n")
        with tempfile.TemporaryDirectory(prefix="mios-t3661-") as td:
            root = Path(td).resolve()
            self.assertNotEqual(root, ROOT)
            for d in (".agents", "usr/share/mios/ai"):
                shutil.copytree(ROOT / d, root / d, symlinks=True)
            for p in SHIMS:  # fresh checkout: nothing rendered yet
                self.assertFalse((root / p).exists())
            subprocess.run([sys.executable, str(ROOT / "tools/render-mios-workspace-agent.py"), "--root", str(root)],
                           check=True, capture_output=True)
            for p in SHIMS:
                self.assertTrue((root / p).is_file(), p)

    def test_budget_lowered_with_the_fold(self):
        toml = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        fb = toml["legibility"]["file_budget"]
        self.assertLessEqual(fb["domains"]["harness"]["max_files"], 112)
        self.assertLessEqual(toml["legibility"]["max_tracked_files"], 4573)

    def test_shims_not_tracked_in_head_tree_listing(self):
        gi = (ROOT / ".gitignore").read_text(encoding="utf-8")
        self.assertNotRegex(gi, r"(?m)^!/\.claude/agents/mios-workspace\.md$")
        self.assertNotRegex(gi, r"(?m)^!/\.codex/agents/")


if __name__ == "__main__":
    unittest.main()
