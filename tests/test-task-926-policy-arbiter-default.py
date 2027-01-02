#!/usr/bin/env python3
# AI-hint: task_926: the policy arbiter is consulted by default and fails closed.
"""task_926: the policy arbiter is consulted by default and fails closed."""
import asyncio, os, re, sys, tomllib, unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
PIPE = REPO / "usr/lib/mios/agent-pipe"
os.environ["MIOS_TOML"] = str(REPO / "usr/share/mios/mios.toml")
sys.path.insert(0, str(PIPE))
import mios_policy as P  # noqa: E402

TOML = tomllib.loads((REPO / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


class Resp:
    def __init__(self, code=200, body=b'{"allow": true}'):
        self.status_code, self.content = code, body
    def json(self):
        import json
        return json.loads(self.content)


class Client:
    def __init__(self, resp=None, exc=None):
        self.resp, self.exc, self.calls = resp, exc, []
    async def post(self, url, json=None, timeout=None):
        self.calls.append((url, json))
        if self.exc:
            raise self.exc
        return self.resp


def verdict(client, tool="powershell_run"):
    async def gc():
        return client
    P.configure(verb_catalog={"powershell_run": {"permission": "interactive"},
                              "web_search": {"permission": "read"}},
                get_client=gc)
    return asyncio.run(P._hitl_arbiter_verdict(tool, {}))


class ArbiterDefault(unittest.TestCase):
    def setUp(self):
        self._fail = P._ARBITER_FAIL_CLOSED if hasattr(P, "_ARBITER_FAIL_CLOSED") else None
        P._HITL_ARBITER_FAIL = "closed"
        if hasattr(P, "_ARBITER_FAIL_CLOSED"):
            P._ARBITER_FAIL_CLOSED = True

    def tearDown(self):
        if self._fail is not None:
            P._ARBITER_FAIL_CLOSED = self._fail

    def test_ssot_default_points_at_local_arbiter(self):
        url = TOML["ai"]["hitl_arbiter_url"]
        port = TOML["ports"]["arbiter"]
        self.assertEqual(url, "http://127.0.0.1:${MIOS_PORTS_ARBITER}")
        self.assertEqual(P._HITL_ARBITER_URL, f"http://127.0.0.1:{port}")
        self.assertEqual(TOML["ai"]["hitl_arbiter_fail"], "closed")

    def test_arbiter_consulted_by_default(self):
        c = Client(Resp())
        self.assertIsNone(verdict(c))
        self.assertEqual(len(c.calls), 1)
        self.assertEqual(c.calls[0][0], P._HITL_ARBITER_URL)
        self.assertTrue(P._HITL_ARBITER_URL.startswith("http://127.0.0.1:"))

    def test_deny_gates_dangerous_verb(self):
        c = Client(Resp(body=b'{"allow": false, "reason": "no"}'))
        self.assertEqual(verdict(c), "no")

    def test_down_arbiter_refuses_and_is_degraded(self):
        r = verdict(Client(exc=ConnectionRefusedError("down")))
        self.assertIn("unreachable", r)
        self.assertTrue(P.arbiter_degraded()["degraded"])
        verdict(Client(Resp()))                      # recovery clears it
        self.assertFalse(P.arbiter_degraded()["degraded"])

    def test_http_error_refuses(self):
        self.assertIn("HTTP 503", verdict(Client(Resp(503, b""))))

    def test_unknown_fail_mode_is_closed_open_is_explicit(self):
        # a typo must not permit; only "open" does
        src = (PIPE / "mios_pipe/access/policy.py").read_text()
        self.assertIn('_HITL_ARBITER_FAIL != "open"', src)
        P._ARBITER_FAIL_CLOSED = False
        self.assertIsNone(verdict(Client(exc=OSError("x"))))

    def test_read_verb_not_sent_to_arbiter(self):
        c = Client(exc=OSError("down"))
        self.assertIsNone(verdict(c, "web_search"))
        self.assertEqual(c.calls, [])


class AllowlistFromSsot(unittest.TestCase):
    def test_no_host_literal_in_server(self):
        src = (PIPE / "server.py").read_text(encoding="utf-8")
        self.assertNotIn("_LEGACY_ALLOWLIST_HOSTS", src)
        block = src[src.index("_env_allowlist ="):src.index("_ALLOWLIST_HOSTS = set(")]
        for host in ("localhost", "mios-llm-light", "mios-open-webui", "host.containers.internal"):
            self.assertNotIn(host, block)
        self.assertNotRegex(block, r"\{\s*[\"']")
        self.assertIn('(_toml_section("security") or {}).get("allowlist_hosts")', src)

    def test_ssot_list_nonempty_and_valid(self):
        hosts = TOML["security"]["allowlist_hosts"]
        self.assertIn("localhost", hosts)
        self.assertTrue(all(h == h.strip().lower() and "/" not in h for h in hosts))


if __name__ == "__main__":
    unittest.main()
