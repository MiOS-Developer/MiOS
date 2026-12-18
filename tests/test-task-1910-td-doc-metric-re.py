#!/usr/bin/env python3
"""TD-8: tools/check-doc-metrics.py re-derives doc line-count claims."""
import os, subprocess, sys, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = os.path.join(ROOT, "tools", "check-doc-metrics.py")
TOML = '[drift.doc_metrics]\ntolerance_pct = 25\nscan_roots = ["docs"]\nexempt_marker = "doc-metric: ignore"\n'


def run(doc_text, git=True):
    with tempfile.TemporaryDirectory() as d:
        def w(rel, text):
            p = os.path.join(d, rel); os.makedirs(os.path.dirname(p), exist_ok=True)
            open(p, "w").write(text)
        w("usr/share/mios/mios.toml", TOML)
        w("src/server.py", "x = 1\n" * 1000)
        w("docs/a.md", doc_text)
        if git:
            subprocess.run(["git", "init", "-q", d], check=True)
            subprocess.run(["git", "-C", d, "add", "-A"], check=True)
        env = dict(os.environ, MIOS_DRIFT_ROOT=d)
        return subprocess.run([sys.executable, TOOL], env=env, capture_output=True, text=True)


class T(unittest.TestCase):
    def test_overclaim_fails(self):
        r = run("`src/server.py` is ~26k lines\n")
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("server.py", r.stdout)

    def test_corrected_passes(self):
        self.assertEqual(run("`src/server.py` is 1,000 lines\n").returncode, 0)
        self.assertEqual(run("src/server.py (~1k)\n").returncode, 0)

    def test_exemption(self):
        self.assertEqual(run("src/server.py ~26k <!-- doc-metric: ignore -->\n").returncode, 0)

    def test_no_adjacent_path_ignored(self):
        self.assertEqual(run("the repo has 26k lines overall\n").returncode, 0)

    def test_degrade_open_without_git(self):
        r = run("src/server.py ~26k lines\n", git=False)
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_repo_docs_clean(self):
        env = dict(os.environ, MIOS_DRIFT_ROOT=ROOT)
        r = subprocess.run([sys.executable, TOOL], env=env, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout)


if __name__ == "__main__":
    unittest.main()
