#!/usr/bin/env python3
# AI-hint: task 2483 -- generators with a drift check must also be refreshed by the mios-gen sync plan.
"""Every generated file the drift gate verifies is also refreshed by [generation.sync]."""
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# (renderer subcommand, committed output path it writes) -- each has a drift check
# (src/mios-rs/miosd/src/drift/projections.rs) and must therefore be in the sync plan.
REQUIRED = [
    ("render-chrony", "etc/chrony.conf"),
    ("render-nut", "etc/ups"),
]


def load_plan(root: Path = ROOT) -> dict:
    with open(root / "usr/share/mios/mios.toml", "rb") as fh:
        return tomllib.load(fh)["generation"]["sync"]


def coverage_gaps(plan: dict) -> list[str]:
    """Problems: missing renderer calls, outputs not under {root}, or bad ordering."""
    ids = [s["id"] for s in plan["steps"]]
    gaps = []
    for sub, out in REQUIRED:
        found = [
            (i, c)
            for i, s in enumerate(plan["steps"])
            for c in s.get("calls", [])
            if c.get("args", [None])[0] == sub
        ]
        if not found:
            gaps.append(f"{sub} is not refreshed by the sync plan")
            continue
        i, call = found[0]
        if not any(a == "{root}/" + out for a in call["args"]):
            gaps.append(f"{sub} does not write {{root}}/{out}")
        # Producers must run before the stages that digest the tree.
        if i > ids.index("indexes.projection"):
            gaps.append(f"{sub} runs after indexes.projection")
    return gaps


class GeneratedArtefactCoverage(unittest.TestCase):
    def test_committed_plan_covers_every_drift_checked_renderer(self):
        self.assertEqual(coverage_gaps(load_plan()), [])

    def test_committed_outputs_exist(self):
        for _, out in REQUIRED:
            self.assertTrue((ROOT / out).exists(), out)

    def test_negative_missing_step_is_reported(self):
        plan = load_plan()
        plan["steps"] = [
            s for s in plan["steps"]
            if not any(c.get("args", [""])[0] == "render-nut" for c in s.get("calls", []))
        ]
        self.assertTrue(any("render-nut" in g for g in coverage_gaps(plan)))

    def test_negative_wrong_output_and_late_order_are_reported(self):
        plan = load_plan()
        steps = plan["steps"]
        for s in steps:
            for c in s.get("calls", []):
                if c.get("args", [""])[0] == "render-chrony":
                    c["args"] = [a.replace("etc/chrony.conf", "etc/other") for a in c["args"]]
        self.assertTrue(any("render-chrony does not write" in g for g in coverage_gaps(plan)))
        late = [s for s in steps if s["id"] != "nut.projection"]
        late.append(next(s for s in steps if s["id"] == "nut.projection"))
        plan["steps"] = late
        self.assertTrue(any("render-nut runs after" in g for g in coverage_gaps(plan)))


if __name__ == "__main__":
    sys.exit(unittest.main(verbosity=1) and 0)
