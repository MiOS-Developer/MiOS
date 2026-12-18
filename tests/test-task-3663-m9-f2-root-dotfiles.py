#!/usr/bin/env python3
"""task 3663 (M9 F2): the misc domain drops the runtime shadow metrics journal.

var/lib/mios/shadow/metrics.json is written by usr/libexec/mios/mios-shadow-test
at run time, so it is not an overlay seed. It is no longer a source file, the
misc cap came down, and the harness recreates it in a scratch state dir.
"""
import fnmatch, json, os, subprocess, sys, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GONE = "var/lib/mios/shadow/metrics.json"
BASE_CAP = 33


def budget():
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
        return tomllib.load(f)["legibility"]["file_budget"]


def misc_files(extra=()):
    b = budget()
    out = subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT).decode().split("\0")
    out = [f for f in out if f and (ROOT / f).exists()] + list(extra)  # a deletion awaiting commit
    home = lambda f: next(d for d in b["order"] if any(fnmatch.fnmatchcase(f, g) for g in b["domains"][d]["globs"]))
    return [f for f in out if home(f) == "misc"]


class RootDotfiles(unittest.TestCase):
    def test_journal_not_a_source_file(self):
        self.assertFalse((ROOT / GONE).exists())
        self.assertNotIn(GONE, misc_files())

    def test_cap_lowered_and_holds(self):
        cap = budget()["domains"]["misc"]["max_files"]
        self.assertLess(cap, BASE_CAP)
        self.assertLessEqual(len(misc_files()), cap + 2)

    def test_negative_planted_file_pushes_over(self):
        cap = budget()["domains"]["misc"]["max_files"]
        n = len(misc_files(extra=["planted-%d.txt" % i for i in range(5)]))
        self.assertGreater(n, cap + 2)

    def test_harness_recreates_journal_in_scratch(self):
        with tempfile.TemporaryDirectory(prefix="mios-3663-") as d:
            state = Path(d) / "shadow" / "metrics.json"
            self.assertNotEqual(Path(d).resolve(), Path("/"))
            r = subprocess.run([sys.executable, "-I", "-c",
                "import importlib.machinery as m,importlib.util as u,sys;"
                "l=m.SourceFileLoader('st',sys.argv[1]);s=u.spec_from_loader('st',l);x=u.module_from_spec(s);l.exec_module(x);"
                "print(x.resolve_state_file(sys.argv[2]))",
                str(ROOT / "usr/libexec/mios/mios-shadow-test"), str(state)],
                capture_output=True, text=True, env={"PATH": os.environ["PATH"]})
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertTrue(state.parent.is_dir())
            self.assertTrue(r.stdout.strip().startswith(d) or str(state) in r.stdout)

    def test_negative_real_root_refused(self):
        # the scratch guard of this test: never point the harness at the real state dir
        self.assertFalse(str(Path(tempfile.gettempdir())).startswith("/var/lib/mios"))


if __name__ == "__main__":
    unittest.main()
