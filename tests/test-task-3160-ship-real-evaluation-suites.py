#!/usr/bin/env python3
# AI-hint: Task 3160 -- the frozen eval suite under usr/share/mios/eval/agent is scored by `mios-bench score --suite` and a regression below its recorded baseline fails; pass^k is the per-task mean of C(c,k)/C(n,k), never (pass@1)^k.
# AI-related: usr/libexec/mios/mios-bench, usr/lib/mios/agent-pipe/mios_pipe/scheduler/bench.py, usr/share/mios/eval/agent/
import json, math, os, shutil, subprocess, sys, tempfile, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
MIOSD_SH = os.path.join(ROOT, "tools/lib/miosd.sh")
EVAL = os.path.join(ROOT, "usr/share/mios/eval/agent")
sys.path.insert(0, os.path.join(ROOT, "usr/lib/mios/agent-pipe"))
from mios_pipe.scheduler import bench as b  # noqa: E402


def dump(obj, path):
    with open(path, "w") as fh:
        json.dump(obj, fh)


def run(*a):
    r = subprocess.run(["bash", MIOSD_SH, "mios-bench", *a], capture_output=True, text=True, timeout=60)
    if r.returncode == 127:
        raise unittest.SkipTest(r.stderr.strip())  # no miosd build; names the build command
    return r


class Estimators(unittest.TestCase):
    def test_pass_at_k_hand_computed(self):
        # n=5, c=2, k=3: 1 - C(3,3)/C(5,3) = 0.9
        self.assertAlmostEqual(b.pass_at_k(5, 2, 3), 1 - math.comb(3, 3) / math.comb(5, 3))
        self.assertAlmostEqual(b.pass_at_k(5, 2, 3), 0.9)

    def test_pass_hat_k_is_per_task_mean_not_power(self):
        tasks = [(4, 4), (4, 2)]  # heterogeneous success rates
        want = (math.comb(4, 2) / math.comb(4, 2) + math.comb(2, 2) / math.comb(4, 2)) / 2
        self.assertAlmostEqual(b.aggregate_pass_hat_k(tasks, 2), want)
        p1 = b.aggregate_pass_at_k(tasks, 1)
        self.assertNotAlmostEqual(b.aggregate_pass_hat_k(tasks, 2), p1 ** 2)


class BaselineGate(unittest.TestCase):
    base = {"k": 4, "metrics": {"pass_at_1": .7, "pass_at_k": 1.0, "pass_hat_k": .3, "pass_and_k_rate": .3}}

    def rep(self, **o):
        r = {"k": 4, "pass_at_1": .7, "pass_at_k": 1.0, "pass_hat_k": .3, "pass_and_k_rate": .3}
        r.update(o)
        return r

    def test_equal_passes_drop_fails_tolerance_absorbs(self):
        self.assertTrue(b.check_baseline(self.rep(), self.base)[0])
        self.assertFalse(b.check_baseline(self.rep(pass_hat_k=.2), self.base)[0])
        self.assertTrue(b.check_baseline(self.rep(pass_hat_k=.2), self.base, 0.15)[0])

    def test_missing_metric_and_k_mismatch_fail(self):
        r = self.rep(); del r["pass_at_k"]
        self.assertFalse(b.check_baseline(r, self.base)[0])
        self.assertFalse(b.check_baseline(self.rep(k=8), self.base)[0])


class FrozenSuiteCli(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-eval-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.d = os.path.join(self.tmp, "eval")
        shutil.copytree(EVAL, self.d)

    def test_shipped_suite_passes(self):
        r = run("score", "--suite", EVAL, "--k", "4")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("[PASS]", r.stdout)

    def test_seeded_regression_fails(self):
        doc = json.load(open(os.path.join(self.d, "frozen-trials.json")))
        for rec in doc["results"]:
            if rec["task"] == "capital_france":
                rec["ok"] = False
        bad = os.path.join(self.tmp, "bad.json")
        dump(doc, bad)
        r = run("score", "--suite", self.d, "--results", bad, "--k", "4")
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("REGRESSION", r.stdout)

    def test_suite_drift_and_missing_baseline_and_coverage_fail(self):
        s = os.path.join(self.d, "suite.json")
        suite = json.load(open(s))
        extra = suite + [{"task": "new_task", "prompt": "x", "expect": "y"}]
        dump(extra, s)
        self.assertEqual(run("score", "--suite", self.d, "--k", "4").returncode, 1)  # no trials
        dump(suite[:-1] + [dict(suite[-1], prompt="changed")], s)
        r = run("score", "--suite", self.d, "--k", "4")
        self.assertEqual(r.returncode, 1, r.stdout)  # sha drift
        os.remove(os.path.join(self.d, "baseline.json"))
        self.assertEqual(run("score", "--suite", self.d, "--k", "4").returncode, 2)

    def test_registered_in_ci(self):
        toml = open(os.path.join(ROOT, "usr/share/mios/mios.toml"), encoding="utf-8").read()
        self.assertIn("tests/test-task-3160-ship-real-evaluation-suites.py", toml)


if __name__ == "__main__":
    unittest.main()
