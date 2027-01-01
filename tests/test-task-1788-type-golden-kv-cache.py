#!/usr/bin/env python3
# AI-hint: task 1788 -- typed KV-cache/context cluster: strict mypy, goldens, kvgc/ctxpack invariants
"""Run as `python3 tests/test-task-1788-type-golden-kv-cache.py`."""
import json
import pathlib
import random
import shutil
import subprocess
import sys
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
PIPE = ROOT / "usr/lib/mios/agent-pipe"
sys.path.insert(0, str(PIPE))

MODS = ("compact", "ctxpack", "kvgc", "promptfmt", "promptver", "tokenize")
GOLDEN_PACK = '[{"budget": 28, "dropped": 2, "kept": 4, "used_tokens": 27}, [20, 28, 12, 48]]'
GOLDEN_COMPACT = ('[{"kept_tokens": 60, "needed": true, "to_keep": 5, "to_summarize": 4}, '
                  '[40, 32, 48, 56, 64]]')


def dump(x):
    return json.dumps(x, sort_keys=True)


class TypedContext(unittest.TestCase):
    @unittest.skipUnless(shutil.which("mypy"), "mypy missing")
    def test_mypy_strict_clean(self):
        files = [f"usr/lib/mios/agent-pipe/mios_pipe/context/{m}.py" for m in MODS]
        r = subprocess.run(["mypy", "--strict", "--follow-imports=silent",
                            "--ignore-missing-imports", *files], cwd=ROOT,
                           capture_output=True, text=True,
                           env={"PATH": "/usr/bin:/bin:/usr/local/bin", "MYPYPATH": str(PIPE)})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_pyproject_gate_lists_modules(self):
        text = (ROOT / "pyproject.toml").read_text()
        for m in MODS:
            self.assertIn(f"mios_pipe/context/{m}.py", text)


class Invariants(unittest.TestCase):
    def test_kvgc_never_evicts_pinned(self):
        from mios_pipe.context.kvgc import plan_gc
        rng = random.Random(1788)
        for _ in range(300):
            files = [{"path": f"f{i}", "mtime": rng.uniform(0, 1000), "size": rng.randint(0, 500)}
                     for i in range(rng.randint(0, 12))]
            pinned = [f["path"] for f in files if rng.random() < 0.4]
            plan = plan_gc(files, ttl_s=rng.choice([0, 100, 500]),
                           max_bytes=rng.choice([0, 100, 1000]), protect=pinned, now=1000.0)
            self.assertFalse(set(plan.evict) & set(pinned))
            self.assertTrue(set(pinned) <= set(plan.kept))

    def test_kvgc_negative_unpinned_is_evicted(self):
        from mios_pipe.context.kvgc import plan_gc
        plan = plan_gc([{"path": "old", "mtime": 0, "size": 1}], ttl_s=10, max_bytes=0, now=100.0)
        self.assertEqual(plan.evict, ["old"])

    def test_ctxpack_never_exceeds_budget(self):
        from mios_pipe.context.ctxpack import pack
        rng = random.Random(1788)
        for _ in range(300):
            items = [{"text": "x" * rng.randint(0, 200), "priority": rng.randint(0, 4)}
                     for _ in range(rng.randint(0, 15))]
            budget, reserve = rng.randint(0, 120), rng.randint(0, 20)
            res = pack(items, budget, reserve=reserve)
            self.assertLessEqual(res.used_tokens, max(0, budget - reserve))
            self.assertEqual(len(res.kept) + len(res.dropped), len(items))


class Goldens(unittest.TestCase):
    def test_pack_golden(self):
        from mios_pipe.context import ctxpack
        items = [{"text": "x" * (n * 4), "priority": p}
                 for n, p in [(10, 1), (5, 3), (20, 2), (7, 3), (3, 0), (12, 2)]]
        r = ctxpack.pack(items, 30, reserve=2)
        self.assertEqual(dump([r.to_dict(), [len(i["text"]) for i in r.kept]]), GOLDEN_PACK)

    def test_compaction_golden(self):
        from mios_pipe.context import compact
        msgs = [{"role": "system", "content": "s" * 40}] + [
            {"role": "user" if i % 2 else "assistant", "content": "m" * (8 * (i + 1))}
            for i in range(8)]
        c = compact.plan_compaction(msgs, 60, keep_recent=2)
        self.assertEqual(dump([c.to_dict(), [len(m["content"]) for m in c.to_keep]]),
                         GOLDEN_COMPACT)
        self.assertNotEqual(dump(compact.plan_compaction(msgs, 500, keep_recent=2).to_dict()),
                            dump(c.to_dict()))


if __name__ == "__main__":
    unittest.main()
