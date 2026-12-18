#!/usr/bin/env python3
# AI-hint: task_3657 M9 F1: three mios-gen-sync indexes are ignored build outputs; budgets lowered by 3.
import os, re, shutil, subprocess, sys, tempfile, unittest
try:
    import tomllib
except ImportError:  # pragma: no cover
    tomllib = None

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRATCH = "/var/tmp/mios-lane-x570-t3657"
RENDERED = ["usr/share/mios/reference/drift-gate-index.tsv",
            "usr/share/mios/reference/pipeline-index.tsv",
            "usr/share/mios/pipe-boundaries.manifest.json"]
GEN = {"gate-index": RENDERED[0], "pipeline-index": RENDERED[1], "pipe-boundaries": RENDERED[2]}


def sh(*a, cwd=None, env=None):
    return subprocess.run(a, cwd=cwd, capture_output=True, text=True, env=env)


def scratch_dir():
    base = SCRATCH if os.path.isdir(SCRATCH) else tempfile.gettempdir()
    d = tempfile.mkdtemp(prefix="t3657-", dir=base)
    assert os.path.realpath(d) != "/" and os.path.realpath(d).startswith(os.path.realpath(base))
    return d


class Budget(unittest.TestCase):
    def setUp(self):
        self.t = tomllib.load(open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb"))

    def test_projections_declares_untracked_and_lowers_max(self):
        d = self.t["legibility"]["file_budget"]["domains"]["projections"]
        self.assertEqual(d.get("rendered_untracked"), RENDERED)
        self.assertLessEqual(d["max_files"], 395)
        self.assertLessEqual(self.t["legibility"]["max_tracked_files"], 4508)

    def test_sync_step_renders_each_output(self):
        steps = self.t["generation"]["sync"]["steps"]
        verbs = {c["args"][0] for s in steps for c in s.get("calls", []) if c.get("tool") == "mios-gen"}
        self.assertTrue(set(GEN) <= verbs)


class Ignored(unittest.TestCase):
    def test_gitignore_ignores_outputs_and_force_add_is_visible(self):
        d = scratch_dir()
        try:
            shutil.copy(os.path.join(ROOT, ".gitignore"), d)
            sh("git", "init", "-q", d)
            for r in RENDERED:
                os.makedirs(os.path.dirname(os.path.join(d, r)), exist_ok=True)
                open(os.path.join(d, r), "w").write("x\n")
                self.assertEqual(sh("git", "check-ignore", "-q", r, cwd=d).returncode, 0, r)
            sh("git", "add", "-A", cwd=d)
            tracked = sh("git", "ls-files", cwd=d).stdout.split()
            self.assertFalse(set(RENDERED) & set(tracked))
            # negative control: planting one back needs git add -f and then counts again
            sh("git", "add", "-f", RENDERED[0], cwd=d)
            self.assertIn(RENDERED[0], sh("git", "ls-files", cwd=d).stdout.split())
        finally:
            shutil.rmtree(d, ignore_errors=True)


@unittest.skipUnless(shutil.which("mios-gen"), "mios-gen not installed")
class Render(unittest.TestCase):
    def test_sync_renders_same_bytes_twice_in_scratch_root(self):
        d = scratch_dir()
        try:
            files = sh("git", "ls-files", "-z", cwd=ROOT).stdout.split("\0")
            for f in filter(None, files):
                if f in RENDERED or not os.path.isfile(os.path.join(ROOT, f)):
                    continue
                dst = os.path.join(d, f)
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                shutil.copy2(os.path.join(ROOT, f), dst)
            runs = []
            for _ in range(2):
                for verb, out in GEN.items():
                    p = sh("mios-gen", verb, "--root", d)
                    if p.returncode and "unknown variant" in p.stderr:
                        self.skipTest("installed mios-gen predates this tree's mios.toml schema")
                    self.assertEqual(p.returncode, 0, p.stderr)
                runs.append([open(os.path.join(d, o), "rb").read() for o in RENDERED])
            self.assertEqual(runs[0], runs[1])
            self.assertTrue(all(runs[0]))
        finally:
            shutil.rmtree(d, ignore_errors=True)


if __name__ == "__main__":
    unittest.main()
