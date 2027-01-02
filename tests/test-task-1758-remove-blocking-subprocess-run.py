#!/usr/bin/env python3
# AI-hint: Task 1758: no blocking subprocess call inside async def; ceph probes non-blocking.
"""Task 1758: no blocking subprocess call inside async def; ceph probes non-blocking."""
import asyncio
import importlib.util
import os
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LINT = os.path.join(ROOT, "tools", "drift-checks.py")
SERVER = os.path.join(ROOT, "usr/lib/mios/agent-pipe/server.py")


def _lint(*files):
    return subprocess.run([sys.executable, LINT, "no-blocking-in-async", *files], capture_output=True, text=True,
                          env={**os.environ, "MIOS_DRIFT_ROOT": ROOT})


def _env_str(key, default=""):
    v = os.environ.get(key)
    return default if v is None else v


class Lint(unittest.TestCase):
    def test_server_clean(self):
        r = _lint(SERVER)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_planted_fails(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "bad.py")
            open(p, "w").write("import subprocess\nasync def f():\n    subprocess.run(['x'])\n")
            r = _lint(p)
            self.assertEqual(r.returncode, 1)
            self.assertIn("bad.py:3", r.stdout)

    def test_sync_def_and_nested_sync_allowed(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "ok.py")
            open(p, "w").write("import subprocess\ndef g():\n    subprocess.run(['x'])\n"
                                "async def f():\n    def h():\n        subprocess.run(['x'])\n")
            self.assertEqual(_lint(p).returncode, 0)


class Probes(unittest.TestCase):
    def _server_src(self):
        return open(SERVER).read()

    def test_timeout_from_env(self):
        src = self._server_src()
        self.assertIn("MIOS_STORAGE_CEPHFS_PROBE_TIMEOUT_S", src)
        self.assertNotIn("timeout=5)", src)

    def test_probe_runs_nonblocking_and_times_out(self):
        # Extract helpers without importing the whole server.
        import ast, contextlib, json
        tree = ast.parse(self._server_src())
        want = {"_ceph_probe_timeout", "_ceph_json"}
        mod = ast.Module([n for n in tree.body if getattr(n, "name", None) in want], [])
        self.assertEqual({n.name for n in mod.body}, want)
        ns = {"os": os, "asyncio": asyncio, "contextlib": contextlib, "json": json, "env_str": _env_str}
        exec(compile(mod, SERVER, "exec"), ns)
        with tempfile.TemporaryDirectory() as d:
            fake = os.path.join(d, "ceph")
            open(fake, "w").write("#!/bin/sh\nif [ \"$1\" = slow ]; then sleep 5; fi\necho '{\"ok\": 1}'\n")
            os.chmod(fake, 0o755)
            old = os.environ.copy()
            os.environ["PATH"] = d + os.pathsep + old["PATH"]
            os.environ["MIOS_STORAGE_CEPHFS_PROBE_TIMEOUT_S"] = "0.5"
            try:
                async def run():
                    ticks = 0

                    async def ticker():
                        nonlocal ticks
                        while True:
                            await asyncio.sleep(0.05)
                            ticks += 1
                    t = asyncio.create_task(ticker())
                    self.assertEqual(await ns["_ceph_json"]("health"), {"ok": 1})
                    t0 = time.time()
                    with self.assertRaises(asyncio.TimeoutError):
                        await ns["_ceph_json"]("slow")
                    el = time.time() - t0
                    t.cancel()
                    return el, ticks
                el, ticks = asyncio.run(run())
            finally:
                os.environ.clear(); os.environ.update(old)
            self.assertLess(el, 2)
            self.assertGreater(ticks, 5)  # loop kept turning during the probe

    def test_timeout_bad_env_falls_back(self):
        import ast
        tree = ast.parse(self._server_src())
        fn = [n for n in tree.body if getattr(n, "name", None) == "_ceph_probe_timeout"][0]
        ns = {"os": os, "env_str": _env_str}
        exec(compile(ast.Module([fn], []), SERVER, "exec"), ns)
        for v, exp in (("abc", 5.0), ("-1", 5.0), ("2.5", 2.5)):
            os.environ["MIOS_STORAGE_CEPHFS_PROBE_TIMEOUT_S"] = v
            try:
                self.assertEqual(ns["_ceph_probe_timeout"](), exp)
            finally:
                del os.environ["MIOS_STORAGE_CEPHFS_PROBE_TIMEOUT_S"]


if __name__ == "__main__":
    unittest.main()
