#!/usr/bin/env python3
# AI-hint: Task 2760 test: mios-git-pre-commit runs [git_pre_commit] tools over staged files, re-stages fixes, blocks on failure.
# AI-related: usr/libexec/mios/mios-git-pre-commit, usr/share/mios/mios.toml
import os
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
HOOK = ROOT / "usr/libexec/mios/mios-git-pre-commit"
TOML = ROOT / "usr/share/mios/mios.toml"

# Stub ruff: --fix strips trailing whitespace; check fails on the token BROKEN.
RUFF = """#!/usr/bin/env python3
import sys
a = sys.argv[1:]
files = [x for x in a if x.endswith('.py')]
if '--fix' in a:
    for f in files:
        t = open(f).read()
        open(f, 'w').write(''.join(l.rstrip() + '\\n' for l in t.splitlines()))
    sys.exit(0)
sys.exit(1 if any('BROKEN' in open(f).read() for f in files) else 0)
"""


class HookTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        t = Path(self.tmp.name)
        self.repo = t / "repo"
        self.repo.mkdir()
        bindir = t / "bin"
        bindir.mkdir()
        (bindir / "ruff").write_text(RUFF)
        (bindir / "ruff").chmod(0o755)
        self.env = dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}",
                        MIOS_TOML=str(TOML), HOME=str(t))
        self.git("init", "-q")
        self.git("config", "user.email", "t@example.invalid")
        self.git("config", "user.name", "t")

    def tearDown(self):
        self.tmp.cleanup()

    def git(self, *a):
        return subprocess.run(["git", *a], cwd=self.repo, env=self.env,
                              capture_output=True, text=True)

    def hook(self):
        return subprocess.run([sys.executable, str(HOOK)], cwd=self.repo,
                              env=self.env, capture_output=True, text=True)

    def test_toml_declares_tools(self):
        cfg = tomllib.loads(TOML.read_text())["git_pre_commit"]["tools"]
        for k in ("ruff", "taplo", "shellcheck", "clippy"):
            self.assertIn(k, cfg)

    def test_fix_is_restaged(self):
        (self.repo / "a.py").write_text("x = 1   \n")
        self.git("add", "a.py")
        r = self.hook()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.git("show", ":a.py").stdout, "x = 1\n")

    def test_syntax_error_blocks(self):
        (self.repo / "a.py").write_text("BROKEN\n")
        self.git("add", "a.py")
        r = self.hook()
        self.assertEqual(r.returncode, 1)
        self.assertIn("commit blocked", r.stderr)

    def test_unstaged_edits_not_autofixed(self):
        (self.repo / "a.py").write_text("x = 1\n")
        self.git("add", "a.py")
        (self.repo / "a.py").write_text("x = 1\ny = 2   \n")
        self.assertEqual(self.hook().returncode, 0)
        self.assertEqual((self.repo / "a.py").read_text(), "x = 1\ny = 2   \n")

    def test_non_matching_files_ignored(self):
        (self.repo / "a.txt").write_text("BROKEN\n")
        self.git("add", "a.txt")
        self.assertEqual(self.hook().returncode, 0)

    def test_missing_required_tool_blocks(self):
        toml = Path(self.tmp.name) / "m.toml"
        toml.write_text('[git_pre_commit]\nenabled = true\n[git_pre_commit.tools.nope]\n'
                        'match = "\\\\.py$"\ncheck = ["mios-no-such-tool"]\nrequired = true\n')
        self.env["MIOS_TOML"] = str(toml)
        (self.repo / "a.py").write_text("x = 1\n")
        self.git("add", "a.py")
        self.assertEqual(self.hook().returncode, 1)


if __name__ == "__main__":
    unittest.main()
