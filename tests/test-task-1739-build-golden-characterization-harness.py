#!/usr/bin/env python3
# AI-hint: Gate for task 1739: the runtime-tool golden characterization harness exists, covers dotfiles-render/computer-use, matches its committed goldens, and detects drift.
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

    def run_case(self, case):
        try:
            return run.run_case(case)
        except run.NotBuilt as why:
            self.skipTest(str(why))

    def test_covers_each_target_tool(self):
        blob = json.dumps(self.cases())
        for tool in ("mios-dotfiles-render", "mios-computer-use"):
            self.assertIn(tool, blob)

    def test_every_case_has_golden_and_matches(self):
        not_built = []
        for c in self.cases():
            gp = run.golden_path(c["id"])
            self.assertTrue(os.path.isfile(gp), "no golden for " + c["id"])
            try:
                got = run.run_case(c)
            except run.NotBuilt as why:  # the cases that need no miosd are still compared
                not_built.append("%s: %s" % (c["id"], why))
                continue
            self.assertEqual(json.load(open(gp, encoding="utf-8")), got, c["id"])
        if not_built:
            self.skipTest("; ".join(not_built))

    def test_goldens_record_nonzero_exit_paths(self):
        rcs = {json.load(open(run.golden_path(c["id"])))["rc"] for c in self.cases()}
        self.assertIn(0, rcs)
        self.assertIn(2, rcs)

    def test_drift_is_detected(self):
        c = copy.deepcopy(next(c for c in self.cases() if c["id"] == "dotfiles-render-unknown-command"))
        c["argv"][-1] = "other"
        want = json.load(open(run.golden_path(c["id"])))
        self.assertNotEqual(want, self.run_case(c))

    def test_golden_has_no_host_paths(self):
        for c in self.cases():
            self.assertNotIn(ROOT, open(run.golden_path(c["id"])).read())


if __name__ == "__main__":
    unittest.main()
