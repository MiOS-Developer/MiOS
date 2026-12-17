#!/usr/bin/env python3
"""tools/patches/tmux-desktop.patch must apply to the newest upstream tmux release.

Run: python3 tests/test-tmux-desktop-patch-applies.py
Env: MIOS_TMUX_SRC_CACHE  tarball cache (default /var/tmp/mios-lane-x570-tmux-patch/src)
     MIOS_TMUX_VERSION    release to test (default 3.8a)
A missing tarball is downloaded; failing to get one is a test failure, not a skip.
"""
import hashlib
import os
import pathlib
import shutil
import subprocess
import tarfile
import tempfile
import unittest
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
PATCH = ROOT / "tools" / "patches" / "tmux-desktop.patch"
VERSION = os.environ.get("MIOS_TMUX_VERSION", "3.8a")
CACHE = pathlib.Path(os.environ.get("MIOS_TMUX_SRC_CACHE", "/var/tmp/mios-lane-x570-tmux-patch/src"))
# GitHub-published asset digests (3.8a: release asset digest).
DIGESTS = {
    "3.8": "e79c699c7e949dccd0a4a125e17b8d1261e311b16979dbc8eb34542f3966d82e",
    "3.8a": "fabf29af2d69e2760f3d07aed912f281907290a25ec4459e31e4b8cff154d0c9",
}


def tarball(version):
    CACHE.mkdir(parents=True, exist_ok=True)
    path = CACHE / f"tmux-{version}.tar.gz"
    if not path.is_file():
        url = f"https://github.com/tmux/tmux/releases/download/{version}/tmux-{version}.tar.gz"
        tmp = path.with_suffix(".part")
        with urllib.request.urlopen(url, timeout=120) as r, open(tmp, "wb") as f:
            shutil.copyfileobj(r, f)
        tmp.replace(path)
    want = DIGESTS.get(version)
    got = hashlib.sha256(path.read_bytes()).hexdigest()
    if want and got != want:
        raise AssertionError(f"{path}: sha256 {got} != {want}")
    return path


def unpack(version, dest):
    with tarfile.open(tarball(version)) as t:
        t.extractall(dest, filter="data")
    return pathlib.Path(dest) / f"tmux-{version}"


def run(cmd, cwd, stdin=None):
    return subprocess.run(cmd, cwd=cwd, stdin=stdin, capture_output=True, text=True)


class TmuxDesktopPatch(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-tmux-patch-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.tree = unpack(VERSION, self.tmp)

    def dry_run(self, patch_path):
        with open(patch_path, "rb") as f:
            return run(["patch", "-p1", "--dry-run", "--fuzz=0"], self.tree, f)

    def test_applies_exactly(self):
        r = self.dry_run(PATCH)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        # "exactly": no offsets, no fuzz, no rejects.
        for word in ("offset", "fuzz", "FAILED"):
            self.assertNotIn(word, r.stdout + r.stderr)

    def test_git_apply_check(self):
        r = run(["git", "apply", "--check", str(PATCH)], self.tree)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_negative_corrupted_patch_is_rejected(self):
        bad = pathlib.Path(self.tmp) / "bad.patch"
        text = PATCH.read_text()
        self.assertIn("\n-\t", text)
        bad.write_text(text.replace("\n-\t", "\n-\tX", 1))  # removed line no longer matches
        self.assertNotEqual(self.dry_run(bad).returncode, 0)

    def test_negative_patch_does_not_apply_twice(self):
        with open(PATCH, "rb") as f:
            self.assertEqual(run(["patch", "-p1", "--fuzz=0", "-s"], self.tree, f).returncode, 0)
        self.assertNotEqual(self.dry_run(PATCH).returncode, 0)


if __name__ == "__main__":
    unittest.main()
