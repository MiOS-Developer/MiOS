#!/usr/bin/env python3
# AI-hint: task_1767 property tests: council diversity subset, arbiter fail-closed tier, blade budget degrade-open; plus strict-mypy gate.
"""Property tests for council_diversity / arbiter / blades.

Uses hypothesis when installed; otherwise a seeded random generator drives the
same properties (stdlib only). Also requires the three modules to be mypy-strict clean.
"""
import importlib
import os
import random
import shutil
import subprocess
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
AP = os.path.join(ROOT, "usr/lib/mios/agent-pipe")
MODS = [os.path.join("mios_pipe", d) for d in
        ("routing/council_diversity.py", "access/arbiter.py", "scheduler/blades.py")]
sys.path.insert(0, AP)

import types


def _stub_if_unimportable(name, **attrs):
    """Hosts without the server stack (fastapi) get a stub for the shim dependency."""
    try:
        getattr(importlib.import_module(name), next(iter(attrs)))
    except Exception:  # noqa: BLE001
        sys.modules.pop(name, None)
        m = types.ModuleType(name)
        m.__dict__.update(attrs)
        sys.modules[name] = m


_stub_if_unimportable("mios_toolsearch", _cosine=lambda a, b: sum(x * y for x, y in zip(a, b)))
_stub_if_unimportable("mios_config", _toml_section=lambda name: {})

cd = importlib.import_module("mios_pipe.routing.council_diversity")
arb = importlib.import_module("mios_pipe.access.arbiter")
bl = importlib.import_module("mios_pipe.scheduler.blades")

try:
    from hypothesis import given, settings, strategies as st
    HAVE_HYP = True
except ImportError:
    HAVE_HYP = False

TIERS = ("read", "write", "interactive")


def dot_cos(a, b):
    na = sum(x * x for x in a) ** 0.5
    nb = sum(x * x for x in b) ** 0.5
    return 0.0 if na == 0 or nb == 0 else sum(x * y for x, y in zip(a, b)) / (na * nb)


def rand_vectors(rng):
    dim = rng.randint(2, 6)
    return [[rng.uniform(-1, 1) for _ in range(dim)] for _ in range(rng.randint(0, 8))], rng.uniform(-0.5, 1.0)


def check_diverse(vecs, thr):
    sel = cd.select_diverse(vecs, thr, dot_cos)
    assert len(set(sel)) == len(sel) and all(0 <= i < len(vecs) for i in sel)
    for a in sel:
        for b in sel:
            if a < b:
                assert dot_cos(vecs[a], vecs[b]) <= thr + 1e-12, (vecs, thr, sel)
    if vecs:
        assert sel, "non-empty council keeps at least one member"


def check_unknown_tier(tier, bt_idx, verb):
    bt = TIERS[bt_idx]
    v = arb.decide(verb, tier, block_tier=bt)
    assert not v.allow and v.rule == "block_tier", (tier, bt)


def check_unknown_blade(name, local, pool):
    if name in pool:
        return
    assert bl.blade_vram_budget(pool, name, local) == bl._as_int(local)


class Properties(unittest.TestCase):
    def test_select_diverse_subset_below_threshold(self):
        rng = random.Random(1767)
        for _ in range(300):
            check_diverse(*rand_vectors(rng))
        if HAVE_HYP:
            f = st.lists(st.lists(st.floats(-1, 1), min_size=3, max_size=3), max_size=8)
            given(f, st.floats(-0.5, 1.0))(settings(max_examples=200)(check_diverse))()

    def test_arbiter_unknown_tier_fails_closed(self):
        rng = random.Random(1767)
        for _ in range(300):
            tier = "".join(rng.choice("abcxyz_ ") for _ in range(rng.randint(0, 8)))
            if tier.strip().lower() in TIERS:
                continue
            check_unknown_tier(tier, rng.randrange(3), "v")
        for t in ("", None, "ROOT", "admin"):
            for i in range(3):
                check_unknown_tier(t, i, "verb")
        # unknown tier against an unknown ceiling still ranks at-or-above it
        self.assertFalse(arb.decide("v", "zzz", block_tier="bogus").allow)
        self.assertTrue(arb.decide("v", "read", block_tier="interactive").allow)

    def test_blade_budget_degrades_open_to_local(self):
        rng = random.Random(1767)
        for _ in range(300):
            pool = {f"b{i}": {"vram_budget_mb": rng.randint(0, 99999)} for i in range(rng.randint(0, 4))}
            local = rng.choice([0, 1, 8192, "4096", "", None, "junk", 12.7])
            check_unknown_blade("ghost", local, pool)
            check_unknown_blade("ghost", local, {})
        # known blade with a capacity wins; zero capacity degrades to local
        self.assertEqual(bl.blade_vram_budget({"a": {"vram_budget_mb": 100}}, "a", 5), 100)
        self.assertEqual(bl.blade_vram_budget({"a": {"vram_budget_mb": 0}}, "a", 5), 5)
        self.assertEqual(bl.blade_vram_budget({}, "a", "junk"), 0)

    def test_negative_controls(self):
        # the property checkers must reject a broken implementation
        with self.assertRaises(AssertionError):
            check_unknown_tier("read", 2, "v")  # a KNOWN lower tier is allowed -> checker trips
        orig = cd.select_diverse
        try:
            cd.select_diverse = lambda v, t, c=dot_cos: list(range(len(v)))  # keeps duplicates
            with self.assertRaises(AssertionError):
                check_diverse([[1.0, 0.0], [1.0, 0.0]], 0.5)
        finally:
            cd.select_diverse = orig

    def test_default_off_gates_return_input(self):
        import asyncio
        nodes = [{"output": "a"}, {"output": "b"}]
        out = asyncio.run(cd.apply_council_gates(nodes, embed_one=None))
        self.assertIs(out[0], nodes)
        self.assertIsNone(out[1])

    def test_modules_mypy_strict_clean(self):
        mypy = shutil.which("mypy")
        if not mypy:
            self.skipTest("mypy not installed")
        r = subprocess.run([mypy, "--strict", *MODS], cwd=AP, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
