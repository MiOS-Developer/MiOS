#!/usr/bin/env python3
# AI-hint: task_3562: agent-pipe refuses a Host or Origin outside the SSOT allowlist; socket stays loopback + peercred unix.
"""task_3562: agent-pipe refuses a Host or Origin outside the SSOT allowlist; socket stays loopback + peercred unix."""
import asyncio, pathlib, sys, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "usr/lib/mios/agent-pipe"))
SEC = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["security"]


class HostGuard(unittest.TestCase):
    def setUp(self):
        from mios_pipe import host_guard
        self.hg, self.cfg = host_guard, host_guard.settings(SEC)

    def test_allowed(self):
        for host, origin in (("localhost:8700", "http://localhost:8700"), ("127.0.0.1:8700", None),
                             ("[::1]:8700", None), ("node.tail1234.ts.net", "https://node.tail1234.ts.net")):
            self.assertIsNone(self.hg.refusal(host, origin, self.cfg), (host, origin))

    def test_evil_host_and_origin_refused(self):
        self.assertRegex(self.hg.refusal("evil.example", None, self.cfg), "Host")
        self.assertRegex(self.hg.refusal("localhost", "http://evil.example", self.cfg), "Origin")
        self.assertRegex(self.hg.refusal("localhost", "null", self.cfg), "Origin")
        self.assertRegex(self.hg.refusal("localhost.evil.example", None, self.cfg), "Host")
        self.assertRegex(self.hg.refusal("x.ts.net.evil.example", None, self.cfg), "Host")

    def test_disabled_passes(self):
        self.assertIsNone(self.hg.refusal("evil.example", None, self.hg.settings({**SEC, "host_guard": False})))

    def test_middleware_403_and_unix_bypass(self):
        try:
            import fastapi  # noqa: F401
        except ImportError:
            # the middleware needs fastapi's JSONResponse: stub the minimum
            import types
            m = types.ModuleType("fastapi"); r = types.ModuleType("fastapi.responses")
            class JSONResponse:
                def __init__(s, status_code, content): s.status_code = status_code
            r.JSONResponse = JSONResponse; sys.modules.update({"fastapi": m, "fastapi.responses": r})
        class Req:
            def __init__(s, h, o, unix=False):
                s.headers, s.scope = {k: v for k, v in (("host", h), ("origin", o)) if v}, {"is_unix_socket": unix}
        async def nxt(r): return "passed"
        run = lambda r: asyncio.run(self.hg.host_guard_mw(r, nxt))
        self.assertEqual(run(Req("localhost", None)), "passed")
        self.assertEqual(run(Req("evil.example", "http://evil.example")).status_code, 403)
        self.assertEqual(run(Req("evil.example", None, unix=True)), "passed")

    def test_registered_in_server(self):
        self.assertIn("_host_guard_mw", (ROOT / "usr/lib/mios/agent-pipe/server.py").read_text())

    def test_socket_loopback_and_unix(self):
        unit = (ROOT / "usr/lib/systemd/system/mios-agent-pipe.socket").read_text()
        self.assertIn("ListenStream=${MIOS_NETWORK_LOOPBACK:-127.0.0.1}:${MIOS_PORTS_AGENT_PIPE:-8700}", unit)
        self.assertIn("ListenStream=/run/mios-agent-pipe/agent-pipe.sock", unit)
        self.assertNotIn("0.0.0.0", unit)


if __name__ == "__main__":
    unittest.main()
