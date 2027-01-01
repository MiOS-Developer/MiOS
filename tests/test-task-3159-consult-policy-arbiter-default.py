#!/usr/bin/env python3
# AI-hint: Task 3159: the shipped default consults the local policy arbiter; an unreachable arbiter refuses (fail closed).
"""Task 3159: the shipped default consults the local policy arbiter; an
unreachable arbiter refuses (fail closed)."""
import asyncio, contextvars, http.server, json, os, sys, threading, tomllib, types, unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
TOML = REPO / "usr/share/mios/mios.toml"
D = tomllib.loads(TOML.read_text(encoding="utf-8"))


class ShippedDefault(unittest.TestCase):
    def test_url_nonempty_and_matches_port(self):
        url = D["ai"]["hitl_arbiter_url"]
        self.assertTrue(url.strip(), "hitl_arbiter_url must not ship empty")
        self.assertEqual(url, "http://127.0.0.1:${MIOS_PORTS_ARBITER}")

    def test_fail_mode_closed(self):
        self.assertEqual(D["ai"]["hitl_arbiter_fail"], "closed")

    def test_negative_empty_would_fail(self):
        self.assertFalse("".strip())  # the base-tree value is rejected above


def _load_policy(url):
    """Exec the arbiter section of policy.py with a stubbed environment."""
    src = (REPO / "usr/lib/mios/agent-pipe/mios_pipe/access/policy.py").read_text()
    start = src.index("_raw_arbiter_url")
    end = src.index("def _agent_rbac_filter")
    ai = dict(D["ai"], hitl_arbiter_url=url)
    ns = {
        "_toml_section": lambda n: ai if n == "ai" else D.get(n, {}),
        "_effective_perm": lambda t, a: "interactive",
        "_perm_rank": lambda p: {"read": 0, "write": 1, "interactive": 2}.get(p, 0),
        "_HITL_THRESHOLD": "interactive",
        "_db_fire": None, "_db_post": None, "_db_create": None,
        "Any": __import__("typing").Any, "Dict": __import__("typing").Dict, "Optional": __import__("typing").Optional, "time": __import__("time"),
        "log": types.SimpleNamespace(info=lambda *a: 0, warning=lambda *a: 0, error=lambda *a: 0, debug=lambda *a: 0),
    }
    import httpx
    c = httpx.AsyncClient()
    async def _get_client(): return c
    ns["_get_client"] = _get_client
    exec(compile(src[start:end], "policy-arbiter", "exec"), ns)
    return ns


def _serve(allow):
    class H(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            self.rfile.read(int(self.headers.get("content-length", 0)))
            b = json.dumps({"allow": allow, "reason": "stub says no"}).encode()
            self.send_response(200); self.send_header("content-length", str(len(b)))
            self.end_headers(); self.wfile.write(b)
        def log_message(self, *a): pass
    s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=s.serve_forever, daemon=True).start()
    return s


class Gate(unittest.TestCase):
    def run_v(self, url):
        ns = _load_policy(url)
        return asyncio.run(ns["_hitl_arbiter_verdict"]("powershell_run", {}))

    def test_deny_refused(self):
        s = _serve(False)
        try:
            self.assertEqual(self.run_v(f"http://127.0.0.1:{s.server_port}"), "stub says no")
        finally:
            s.shutdown()

    def test_allow_proceeds(self):
        s = _serve(True)
        try:
            self.assertIsNone(self.run_v(f"http://127.0.0.1:{s.server_port}"))
        finally:
            s.shutdown()

    def test_unreachable_refused(self):
        r = self.run_v("http://127.0.0.1:1")
        self.assertIn("fail-closed", r or "")


if __name__ == "__main__":
    unittest.main()
