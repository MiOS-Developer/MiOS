#!/usr/bin/env python3
# AI-hint: task_1759: planner/compute-judge calls ride the pooled httpx client.
"""task_1759: planner/compute-judge calls ride the pooled httpx client."""
import asyncio, os, sys, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PIPE = os.path.join(ROOT, "usr/lib/mios/agent-pipe")
sys.path.insert(0, PIPE)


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


if __name__ == "__main__":
    unittest.main()
