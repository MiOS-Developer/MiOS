#!/usr/bin/env python3
"""M9 F1 (task 3655): Quadlets, .desktop launchers and blade drop-ins are build outputs.

The build renders them from the SSOT (generation.sync steps), so they must not be
tracked, must be git-ignored, and the legibility budget must be lowered with the fold.
Hand-written siblings must stay tracked. Run: python3 tests/test-task-3655-m9-f1-quadlets-desktop.py
"""
import subprocess
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HAND_WRITTEN = [
    "usr/share/applications/mios-field.desktop",
    "usr/share/applications/mios-winapp.desktop",
    "usr/share/applications/hyprland-mimeapps.list",
    "usr/share/mios/dropins/bare-metal-only.conf",
    "usr/share/mios/dropins/mios-virt-gate.conf",
    "usr/share/mios/dropins/mios-wsl2.conf",
    "usr/share/containers/systemd/users/mios-coderun-sandbox@.container",
    "usr/share/containers/systemd/users/mios-microvm-krun@.container",
]
FOLD_MARK = "# M9 F1 (task 3655)"


def git(*args, check=True):
    return subprocess.run(["git", "-C", str(ROOT), *args], capture_output=True, text=True, check=check).stdout


def folded_paths():
    """Paths the .gitignore fold block lists, one per line after the marker."""
    lines = (ROOT / ".gitignore").read_text().splitlines()
    if FOLD_MARK not in "\n".join(lines):
        return []
    start = next(i for i, l in enumerate(lines) if l.startswith(FOLD_MARK))
    return [l[1:] for l in lines[start + 1:] if l.startswith("/usr/")]


def still_tracked(paths):
    """Folded paths that exist in the tree (a tracked copy that was not removed)."""
    return [p for p in paths if (ROOT / p).exists()]


class Fold(unittest.TestCase):
    def test_fold_block_covers_every_output_kind(self):
        paths = folded_paths()
        self.assertGreaterEqual(len(paths), 59)
        for prefix in ("usr/share/containers/systemd/", "usr/share/applications/", "usr/share/mios/dropins/"):
            self.assertTrue(any(p.startswith(prefix) for p in paths), prefix)

    def test_no_folded_output_is_present_in_tree(self):
        self.assertEqual(still_tracked(folded_paths()), [])

    def test_folded_outputs_are_ignored(self):
        paths = folded_paths()
        out = git("check-ignore", "--no-index", *paths, check=False).split("\n")
        self.assertEqual(sorted(p for p in paths if p not in out), [])

    def test_hand_written_siblings_stay(self):
        paths = set(folded_paths())
        for p in HAND_WRITTEN:
            self.assertNotIn(p, paths, p)
            self.assertTrue((ROOT / p).is_file(), p)

    def test_build_renders_them(self):
        steps = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["generation"]["sync"]["steps"]
        args = {tuple(c.get("args", [])[:1]) for s in steps for c in s.get("calls", [])}
        for verb in ("pod-quadlets", "render-desktop", "blade-dropins"):
            self.assertIn((verb,), args, verb)

    def test_budget_lowered_with_the_fold(self):
        lg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["legibility"]
        self.assertLessEqual(lg["file_budget"]["domains"]["projections"]["max_files"], 458 - 59)
        self.assertLessEqual(lg["max_tracked_files"] if "max_tracked_files" in lg else lg["file_budget"].get("max_tracked_files", 0), 4588 - 59)


class Negatives(unittest.TestCase):
    def test_present_file_is_reported(self):
        self.assertEqual(still_tracked(["usr/share/mios/mios.toml"]), ["usr/share/mios/mios.toml"])

    def test_missing_file_is_not_reported(self):
        self.assertEqual(still_tracked(["usr/share/applications/mios-nonexistent.desktop"]), [])


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False).result.wasSuccessful() else 1)
