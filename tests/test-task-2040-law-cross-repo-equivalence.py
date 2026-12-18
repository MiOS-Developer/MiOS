#!/usr/bin/env python3
"""Task 2040: the Law-15 cross-repo equivalence gate detects registry/template/fixture divergence."""
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOOL = ROOT / "tools" / "check-cross-repo-equivalence.py"
TREES = ["usr/share/mios/theme/templates", "usr/share/mios/theme/fixtures"]
TOML = "usr/share/mios/mios.toml"


def run(root, boot):
    return subprocess.run([sys.executable, str(TOOL), "--root", str(root), "--bootstrap", str(boot)],
                          capture_output=True, text=True)


class CrossRepo(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.a, self.b = self.tmp / "a", self.tmp / "b"
        for repo in (self.a, self.b):
            for t in TREES:
                shutil.copytree(ROOT / t, repo / t)
            (repo / TOML).parent.mkdir(parents=True, exist_ok=True)
        # the gate config comes from the root SSOT; give both repos a small registry
        cfg = (ROOT / TOML).read_text().split("[dotfiles.cross_repo]")[1].split("\n\n")[0]
        self.reg = '[dotfiles.registry.x]\nsurface = "one"\n'
        (self.a / TOML).write_text("[dotfiles]\n[dotfiles.cross_repo]" + cfg + "\n\n" + self.reg)
        (self.b / TOML).write_text(self.reg)

    def test_identical_passes(self):
        r = run(self.a, self.b)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_registry_divergence(self):
        (self.b / TOML).write_text(self.reg.replace("one", "two"))
        r = run(self.a, self.b)
        self.assertEqual(r.returncode, 1)
        self.assertIn("dotfiles.registry", r.stdout)

    def test_template_divergence(self):
        f = next((self.b / TREES[0]).iterdir())
        f.write_bytes(f.read_bytes() + b"x")
        r = run(self.a, self.b)
        self.assertEqual(r.returncode, 1)
        self.assertIn(f.name, r.stdout)

    def test_fixture_missing_and_extra(self):
        f = next(p for p in (self.b / TREES[1]).iterdir() if p.is_file())
        f.unlink()
        (self.b / TREES[1] / "extra.json").write_text("{}")
        r = run(self.a, self.b)
        self.assertEqual(r.returncode, 1)
        self.assertIn("only in bootstrap", r.stdout)
        self.assertIn("only in mios.git", r.stdout)

    def test_absent_sibling_skips(self):
        r = run(self.a, self.tmp / "nope")
        self.assertEqual(r.returncode, 0)
        self.assertIn("skipped", r.stdout)

    def test_wired(self):
        self.assertIn("verify-both-repos", (ROOT / "Justfile").read_text())
        self.assertIn("check_cross_repo_equivalence", (ROOT / "automation/98-drift-checks.sh").read_text())


if __name__ == "__main__":
    unittest.main()
