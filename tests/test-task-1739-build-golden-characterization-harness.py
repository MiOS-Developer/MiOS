#!/usr/bin/env python3
# AI-hint: Gate for task 1739: the runtime-tool golden characterization harness exists, covers daemon/dotfiles-render/computer-use, matches its committed goldens, and detects drift.
# AI-related: tests/characterization/run.py, tests/characterization/cases.json, tests/characterization/goldens
import copy, json, os, sys, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CH = os.path.join(ROOT, "tests", "characterization")
sys.path.insert(0, CH)
run = __import__("run") if os.path.exists(os.path.join(CH, "run.py")) else None


class Missing(unittest.TestCase):
    def test_harness_exists(self):
        self.assertIsNotNone(run, "tests/characterization/run.py missing")


@unittest.skipIf(run is None, "harness missing")
class Harness(unittest.TestCase):
    def cases(self):
        return run.load_cases()

    def test_covers_each_target_tool(self):
        blob = json.dumps(self.cases())
        for tool in ("probe_daemon", "mios-dotfiles-render", "mios-computer-use"):
            self.assertIn(tool, blob)

    def test_every_case_has_golden_and_matches(self):
        for c in self.cases():
            with self.subTest(c["id"]):
                gp = run.golden_path(c["id"])
                self.assertTrue(os.path.isfile(gp), "no golden for " + c["id"])
                got = run.run_case(c)
                if got["rc"] == 127:  # tools/lib/miosd.sh found no build and names the command
                    self.skipTest(got["stderr"].strip())
                self.assertEqual(json.load(open(gp, encoding="utf-8")), got)

    def test_goldens_record_nonzero_exit_paths(self):
        rcs = {json.load(open(run.golden_path(c["id"])))["rc"] for c in self.cases()}
        self.assertIn(0, rcs)
        self.assertIn(2, rcs)

    def test_drift_is_detected(self):
        c = copy.deepcopy(next(c for c in self.cases() if c["id"] == "dotfiles-render-unknown-command"))
        c["argv"][-1] = "other"
        want = json.load(open(run.golden_path(c["id"])))
        self.assertNotEqual(want, run.run_case(c))

    def test_golden_has_no_host_paths(self):
        for c in self.cases():
            self.assertNotIn(ROOT, open(run.golden_path(c["id"])).read())


if __name__ == "__main__":
    unittest.main()
