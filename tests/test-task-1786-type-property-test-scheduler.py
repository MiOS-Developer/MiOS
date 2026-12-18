#!/usr/bin/env python3
# AI-hint: task 1786 invariants for scheduler/models.py (seeded randomized properties; hypothesis is not installed on this host).
import random
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "usr/lib/mios/agent-pipe"))

from mios_pipe.scheduler import models as m  # noqa: E402


def rand_lanes(rng):
    return [m.LaneRef(name=f"l{i}", priority=float(rng.randint(0, 9)),
                      pinned=rng.random() < 0.3) for i in range(rng.randint(0, 12))]


class SchedulerProps(unittest.TestCase):
    def test_admission_never_overcommits(self):
        rng = random.Random(1786)
        for _ in range(500):
            b = m.VramBudget(budget_mb=rng.randint(0, 4000), used_mb=rng.randint(0, 4000))
            for _ in range(10):
                d = m.admit(b, rng.randint(0, 2000))
                nb = m.commit(b, d)
                if d.admit:
                    self.assertLessEqual(nb.used_mb, max(b.budget_mb, b.used_mb))
                else:
                    self.assertEqual(nb, b)
                b = nb

    def test_preempt_monotonic_and_skips_pinned(self):
        rng = random.Random(2)
        for _ in range(300):
            lanes = rand_lanes(rng)
            prev = set()
            for p in range(0, 11):
                plan = m.plan_preempt(lanes, float(p))
                cur = set(plan.victims)
                self.assertTrue(prev <= cur)
                pinned = {l.name for l in lanes if l.pinned}
                self.assertFalse(cur & pinned)
                prev = cur

    def test_evict_never_drops_pinned(self):
        rng = random.Random(3)
        for _ in range(300):
            lanes = rand_lanes(rng)
            out = m.evict_lanes(lanes, rng.randint(0, 20))
            self.assertFalse(set(out) & {l.name for l in lanes if l.pinned})

    def test_degrade_open_and_negatives(self):
        self.assertTrue(m.admit(None, 10).admit)
        self.assertTrue(m.admit(m.VramBudget(budget_mb=1), "junk").admit)
        self.assertFalse(m.admit(m.VramBudget(budget_mb=100, used_mb=90), 50).admit)
        with self.assertRaises(Exception):
            m.VramBudget(budget_mb=-1)
        with self.assertRaises(Exception):
            m.SloTarget(slo_class="x", budget_s=0)


if __name__ == "__main__":
    unittest.main()
