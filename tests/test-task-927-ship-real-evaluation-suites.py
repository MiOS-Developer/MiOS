#!/usr/bin/env python3
# AI-hint: task_927 -- scored frozen-suite gate: `mios-bench eval` fails on a regression below the recorded baseline; estimators are per-task.
import json, math, os, shutil, subprocess, sys, tempfile, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
sys.path.insert(0, os.path.join(ROOT, "usr/lib/mios/agent-pipe"))
MIOSD_SH = os.path.join(ROOT, "tools/lib/miosd.sh")
from mios_pipe.scheduler import bench as mb  # noqa: E402


def trials(spec):
    return [{"task": t, "ok": i < c, "error": False} for t, (n, c) in spec.items() for i in range(n)]


class T(unittest.TestCase):
    def run_cli(self, *a, **kw):
        r = subprocess.run(["bash", MIOSD_SH, "mios-bench", *a], capture_output=True, text=True, **kw)
        if r.returncode == 127:
            raise unittest.SkipTest(r.stderr.strip())  # no miosd build; names the build command
        return r

    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.d, True)
        self.w = lambda name, obj: (json.dump(obj, open(os.path.join(self.d, name), "w")), os.path.join(self.d, name))[1]
        self.suite = self.w("suite.json", [{"task": "a"}, {"task": "b"}])
        self.good = self.w("good.json", trials({"a": (4, 4), "b": (4, 2)}))
        self.base = os.path.join(self.d, "base.json")

    def test_estimators_per_task(self):
        tasks = [(4, 4), (4, 0)]
        self.assertAlmostEqual(mb.aggregate_pass_hat_k(tasks, 2), 0.5)
        self.assertNotAlmostEqual(mb.aggregate_pass_hat_k(tasks, 2), 0.5 ** 2)
        self.assertAlmostEqual(mb.pass_at_k(4, 1, 2), 1 - math.comb(3, 2) / math.comb(4, 2))

    def test_record_then_pass(self):
        r = self.run_cli("eval", "--suite", self.suite, "--trials", self.good, "--baseline", self.base, "--k", "2", "--record")
        self.assertEqual(r.returncode, 0, r.stderr)
        r = self.run_cli("eval", "--suite", self.suite, "--trials", self.good, "--baseline", self.base)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_regression_fails(self):
        self.run_cli("eval", "--suite", self.suite, "--trials", self.good, "--baseline", self.base, "--k", "2", "--record")
        bad = self.w("bad.json", trials({"a": (4, 4), "b": (4, 1)}))
        r = self.run_cli("eval", "--suite", self.suite, "--trials", bad, "--baseline", self.base)
        self.assertEqual(r.returncode, 1)
        self.assertIn("regressed", r.stderr)

    def test_tolerance_allows_small_drop(self):
        self.run_cli("eval", "--suite", self.suite, "--trials", self.good, "--baseline", self.base, "--k", "2", "--record")
        bad = self.w("bad.json", trials({"a": (4, 4), "b": (4, 1)}))
        r = self.run_cli("eval", "--suite", self.suite, "--trials", bad, "--baseline", self.base, "--tolerance", "0.5")
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_suite_not_frozen_fails(self):
        self.run_cli("eval", "--suite", self.suite, "--trials", self.good, "--baseline", self.base, "--k", "2", "--record")
        extra = self.w("extra.json", trials({"a": (4, 4), "b": (4, 2), "c": (4, 4)}))
        r = self.run_cli("eval", "--suite", self.suite, "--trials", extra, "--baseline", self.base)
        self.assertEqual(r.returncode, 1)
        self.assertIn("frozen suite", r.stderr)

    def test_missing_inputs_error(self):
        r = self.run_cli("eval", "--trials", os.path.join(self.d, "nope.json"), "--baseline", self.base)
        self.assertEqual(r.returncode, 2)

    def test_eval_table_present(self):
        import tomllib
        t = tomllib.load(open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb"))
        self.assertIn("baseline", t["eval"])
        self.assertIn("tolerance", t["eval"])

    def _shipped(self):
        import tomllib
        t = tomllib.load(open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb"))
        return t, {k: os.path.join(ROOT, t["eval"][k]) for k in ("suite", "trials", "baseline")}

    def test_shipped_suite_scores_at_baseline(self):
        t, p = self._shipped()
        for f in p.values():
            self.assertTrue(os.path.isfile(f), f)
        suite = json.load(open(p["suite"]))
        self.assertGreaterEqual(len(suite), 5)
        self.assertTrue(all(s.get("prompt") and s.get("expect") for s in suite))
        r = self.run_cli("eval", cwd=ROOT)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_shipped_regression_fails(self):
        _, p = self._shipped()
        recs = json.load(open(p["trials"]))["results"]
        bad = [dict(r, ok=False) if r["task"] == recs[0]["task"] else r for r in recs]
        f = self.w("bad.json", {"results": bad})
        r = self.run_cli("eval", "--trials", f)
        self.assertEqual(r.returncode, 1, r.stderr)

    def test_registered_in_ci_unit_tier(self):
        t, _ = self._shipped()
        self.assertIn("tests/test-task-927-ship-real-evaluation-suites.py", t["ci"]["tiers"]["unit"])


if __name__ == "__main__":
    unittest.main()
