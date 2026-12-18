#!/usr/bin/env python3
"""task_1759: planner/compute-judge calls ride the pooled httpx client; the
no-adhoc-httpx-client drift gate rejects a planted per-call client."""
import asyncio, os, shutil, subprocess, sys, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PIPE = os.path.join(ROOT, "usr/lib/mios/agent-pipe")
sys.path.insert(0, PIPE)


def gate(root):
    env = dict(os.environ, MIOS_DRIFT_ROOT=root)
    return subprocess.run([sys.executable, os.path.join(ROOT, "tools/drift-checks.py"),
                           "no-adhoc-httpx-client"], env=env, capture_output=True, text=True)


class Pool(unittest.TestCase):
    def setUp(self):
        import httpx
        from mios_pipe.kernel import httpclient, outbound
        self.httpx, self.hc, self.ob = httpx, httpclient, outbound
        self.saved = httpclient._client

    def tearDown(self):
        self.hc._client = self.saved

    def test_uses_pool_with_per_request_timeout(self):
        seen = []

        def h(req):
            seen.append(req)
            return self.httpx.Response(200, json={"ok": 1})
        pool = self.httpx.AsyncClient(transport=self.httpx.MockTransport(h))
        self.hc._client = pool
        orig = self.httpx.AsyncClient
        self.httpx.AsyncClient = lambda *a, **k: self.fail("ad-hoc client opened")
        try:
            r = asyncio.run(self.ob.post_json("http://x.invalid/v1", json={"a": 1},
                                              headers={}, timeout=7.0))
        finally:
            self.httpx.AsyncClient = orig
        self.assertEqual(r.json(), {"ok": 1})
        self.assertEqual(len(seen), 1)

    def test_degrades_open_when_pool_unset(self):
        self.hc._client = None
        made = []
        orig = self.httpx.AsyncClient

        def fake(*a, **k):
            made.append(k)
            return orig(transport=self.httpx.MockTransport(
                lambda req: self.httpx.Response(200, json={"ok": 2})), **k)
        self.httpx.AsyncClient = fake
        try:
            r = asyncio.run(self.ob.post_json("http://x.invalid/v1", json={},
                                              headers={}, timeout=3.0))
        finally:
            self.httpx.AsyncClient = orig
        self.assertEqual(r.json(), {"ok": 2})
        self.assertEqual(made[0]["timeout"], 3.0)

    def test_planner_and_server_have_no_adhoc_client(self):
        for rel in ("mios_pipe/routing/planner.py", "server.py"):
            src = open(os.path.join(PIPE, rel)).read()
            self.assertNotIn("httpx.AsyncClient(", src, rel)


class Gate(unittest.TestCase):
    def test_clean_tree_passes(self):
        r = gate(ROOT)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def _scratch(self):
        d = tempfile.mkdtemp(prefix="mios-gate-")
        self.addCleanup(shutil.rmtree, d, True)
        os.makedirs(os.path.join(d, "usr/share/mios"))
        shutil.copy(os.path.join(ROOT, "usr/share/mios/mios.toml"), os.path.join(d, "usr/share/mios/mios.toml"))
        os.makedirs(os.path.join(d, "usr/lib/mios/agent-pipe/mios_pipe/routing"))
        return d

    def test_planted_client_rejected(self):
        d = self._scratch()
        open(os.path.join(d, "usr/lib/mios/agent-pipe/mios_pipe/routing/new.py"), "w").write(
            "import httpx\nasync def f():\n    async with httpx.AsyncClient(timeout=1) as s:\n        pass\n")
        r = gate(d)
        self.assertEqual(r.returncode, 1)
        self.assertIn("routing/new.py", r.stdout)

    def test_comment_and_tests_ignored(self):
        d = self._scratch()
        base = os.path.join(d, "usr/lib/mios/agent-pipe")
        open(os.path.join(base, "ok.py"), "w").write("# httpx.AsyncClient( only in a comment\n")
        open(os.path.join(base, "test_x.py"), "w").write("httpx.AsyncClient(\n")
        self.assertEqual(gate(d).returncode, 0)


if __name__ == "__main__":
    unittest.main()
