#!/usr/bin/env python3
# AI-hint: Tests of mios-fleet-plan.py: a workstream stays on one head and the ready work is shared out evenly.
# AI-related: tools/mios-fleet-plan.py
import importlib.util
import unittest
from pathlib import Path
from unittest import mock

SPEC = importlib.util.spec_from_file_location("fleet_plan", Path(__file__).with_name("mios-fleet-plan.py"))
plan = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(plan)


class FleetPlan(unittest.TestCase):
    def test_ready_work_is_shared_by_workstream(self):
        rows = [dict(id=f"t{i}", status="pending", workstream=scope)
                for i, scope in enumerate(["A", "a", "B", "C"])]
        rows.append(dict(id="t9", status="completed", workstream="D"))
        owners = plan.shard_scopes(rows, {"t0", "t1", "t2", "t3"}, ["one", "two"])
        self.assertEqual(owners, {"a": "one", "b": "two", "c": "two"})
        self.assertEqual(plan.task_scope(dict(id="t", workstream=" ", domain="d ")), "d")

    def test_a_wrong_fleet_is_refused(self):
        with mock.patch.object(plan.subprocess, "check_output", return_value="abc\n"):
            for release, nodes, heads, slots, why in (
                    ("other", ["a"], ["a"], 12, "release mismatch"), ("abc", ["a", "a"], ["a"], 12, "invalid fleet"),
                    ("abc", ["a"], ["b"], 12, "invalid fleet"), ("abc", ["a"], ["a"], 11, "twelve")):
                with self.subTest(why), self.assertRaisesRegex(ValueError, why):
                    plan.project(Path("/"), release, nodes, heads, slots)


if __name__ == "__main__":
    unittest.main()
