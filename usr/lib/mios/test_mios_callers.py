#!/usr/bin/env python3
# AI-hint: Tests mios_callers: an account that is not allowed gets 401 from MiOS-MCP, the desktop control server and agent-pipe whatever it sends, an allowed one works, and a session stays with its account. The kernel lookup and the three servers are the real ones.
# AI-related: /usr/lib/mios/mios_callers.py, /usr/libexec/mios/mios-mcp-server, /usr/libexec/mios/mios-computer-use-server, /usr/lib/mios/agent-pipe/server.py
# AI-functions: load, serve, TestOwner, TestWhoIsAllowed, TestServers
"""WHEN a program of this machine calls a tool server THE SYSTEM SHALL serve it only if its account may use the tools."""
import http.client
import http.server
import importlib.machinery
import importlib.util
import io
import json
import os
import socket
import struct
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / "usr/lib/mios"), str(ROOT / "usr/lib/mios/agent-pipe")]
if importlib.util.find_spec("mcp") is None or importlib.util.find_spec("fastapi") is None:
    python = "/usr/lib/mios/agents/.venv/bin/python3"
    if os.path.realpath(python) == os.path.realpath(sys.executable) or not os.access(python, os.X_OK):
        raise SystemExit(f"{python} is required")
    os.execv(python, [python, *sys.argv])

import mios_callers as callers  # noqa: E402
import uvicorn  # noqa: E402
from starlette.responses import JSONResponse  # noqa: E402

ME = os.getuid()
METHODS = ("GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD")
FORGED = {"X-Forwarded-For": "127.0.0.1", "Forwarded": "for=127.0.0.1", "X-Forwarded-User": "root", "X-MiOS-User": "user",
          "Authorization": "Bearer x", "Cookie": "mios_portal=x", "Tailscale-User-Login": "owner@example.com"}
POLICY = {"accounts": ["root"], "group": "wheel", "forwarders": ["tailscaled.service"]}


def load(program):
    loader = importlib.machinery.SourceFileLoader(program.replace("-", "_"), str(ROOT / "usr/libexec/mios" / program))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
    loader.exec_module(module)
    return module


def serve(test, app, **settings):
    """The port of an ASGI app on loopback, with the settings its program starts it with."""
    sock = socket.create_server(("127.0.0.1", 0))
    server = uvicorn.Server(uvicorn.Config(app, **{**settings, "log_level": "critical", "timeout_graceful_shutdown": 1}))
    thread = threading.Thread(target=server.run, args=([sock],), daemon=True)
    thread.start()

    def stop():
        server.should_exit = True
        thread.join(10)
        sock.close()
    test.addCleanup(stop)
    while not server.started:
        time.sleep(0.02)
    return sock.getsockname()[1]


def ask(port, method, path, body=None, **headers):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=20)
    try:
        connection.request(method, path, body, {k.replace("_", "-"): v for k, v in headers.items()})
        answer = connection.getresponse()
        return answer.status, {k.lower(): v for k, v in answer.getheaders()}, b"" if "event-stream" in (
            answer.getheader("content-type") or "") else answer.read()
    finally:
        connection.close()


def stranger(test, policy=POLICY):
    """This test's account is nobody the tools know, as mios-editor is."""
    for patch in (mock.patch.object(callers, "OWN_UID", -1), mock.patch.object(callers, "OWNER_UID", -1), mock.patch.object(callers, "_policy", lambda: policy),
                  mock.patch.object(callers, "_administrator", lambda _uid: False)):     # not the machine's own database
        patch.start()
        test.addCleanup(patch.stop)


class TestOwner(unittest.TestCase):
    """The kernel's answer, without any privilege."""

    def test_the_kernel_names_the_account_that_holds_the_socket(self):
        for host, family in (("127.0.0.1", socket.AF_INET), ("::1", socket.AF_INET6)):
            with socket.create_server((host, 0), family=family) as server:
                client = socket.create_connection(server.getsockname()[:2])
                accepted, peer = server.accept()
                self.assertEqual(callers.owner(peer, accepted.getsockname())[0], ME, host)
                client.sendall(b"x")
                client.close()          # sent a request and left: an old kernel would now say root
                self.assertIsNone(callers.owner(peer, accepted.getsockname()), host)
                accepted.close()

    def test_a_caller_from_elsewhere_has_no_owner_here(self):
        for peer in (("127.0.0.1", 1), ("100.101.102.103", 40000), ("", 0), ("nonsense", 5)):
            self.assertIsNone(callers.owner(peer, ("127.0.0.1", 8770)), peer)


class TestProcOwner(unittest.TestCase):
    """The fallback proves the same live socket, never a privileged forwarder."""

    peer, here = ("127.0.0.1", 41000), ("127.0.0.1", 8770)

    @staticmethod
    def endpoint(point, family):
        packed = socket.inet_pton(family, point[0])
        words = struct.unpack("=" + "I" * (len(packed) // 4), packed)
        return "".join(f"{word:08X}" for word in words) + f":{point[1]:04X}"

    def row(self, peer=None, here=None, family=socket.AF_INET, uid=1007, inode=12345):
        return (f"0: {self.endpoint(peer or self.peer, family)} {self.endpoint(here or self.here, family)} "
                f"01 00000000:00000000 00:00000000 00000000 {uid} 0 {inode}\n")

    def lookup(self, text, family=socket.AF_INET, peer=None, here=None):
        with mock.patch("builtins.open", return_value=io.StringIO(text)):
            return callers._proc_owner(family, peer or self.peer, here or self.here)

    def test_exact_live_nonroot_socket_in_both_families(self):
        for family, peer, here in ((socket.AF_INET, self.peer, self.here),
                                   (socket.AF_INET6, ("::1", 41000), ("::1", 8770))):
            with self.subTest(family=family):
                self.assertEqual(self.lookup("local_address rem_address inode\n" + self.row(peer, here, family),
                                             family, peer, here), (1007, 0))

    def test_root_closed_and_ambiguous_sockets_are_not_identified(self):
        for rows in (self.row(uid=0), self.row(uid=-1), self.row(inode=0), self.row(inode=-1),
                     self.row() + self.row(uid=1008), self.row() + self.row()):
            with self.subTest(rows=rows):
                self.assertIsNone(self.lookup("local_address rem_address inode\n" + rows))

    def test_matching_only_one_port_or_address_does_not_grant_access(self):
        for peer, here in ((("127.0.0.2", 41000), self.here), (self.peer, ("127.0.0.2", 8770)),
                           (("127.0.0.1", 41001), self.here), (self.peer, ("127.0.0.1", 8771)),
                           (self.here, self.peer)):
            with self.subTest(peer=peer, here=here):
                self.assertIsNone(self.lookup("local_address rem_address inode\n" + self.row(peer, here)))

    def test_malformed_missing_or_unreadable_tables_fail_closed(self):
        for text in ("", self.row(), "local_address inode\ntruncated\n",
                     "local_address inode\n" + self.row().replace("0100007F", "not-an-ip")):
            with self.subTest(text=text):
                self.assertIsNone(self.lookup(text))
        with mock.patch("builtins.open", side_effect=PermissionError):
            self.assertIsNone(callers._proc_owner(socket.AF_INET, self.peer, self.here))

    def test_scoped_ipv6_cannot_be_disambiguated_by_procfs(self):
        with mock.patch("builtins.open") as opened:
            self.assertIsNone(callers._proc_owner(socket.AF_INET6, ("fe80::1", 41000, 0, 2), ("fe80::2", 8770, 0, 2)))
            opened.assert_not_called()

    def test_proc_uses_the_querying_threads_network_namespace(self):
        with mock.patch("builtins.open", return_value=io.StringIO("local_address inode\n" + self.row())) as opened:
            self.assertEqual(callers._proc_owner(socket.AF_INET, self.peer, self.here), (1007, 0))
            opened.assert_called_once_with("/proc/thread-self/net/tcp", encoding="ascii")

    def test_fallback_is_used_only_after_diag_has_no_answer(self):
        with mock.patch.object(callers, "_diag_owner", return_value=(0, 77)), \
                mock.patch.object(callers, "_proc_owner") as fallback:
            self.assertEqual(callers.owner(self.peer, self.here), (0, 77))
            fallback.assert_not_called()
        with mock.patch.object(callers, "_diag_owner", return_value=None), \
                mock.patch.object(callers, "_proc_owner", return_value=(1007, 0)) as fallback:
            self.assertEqual(callers.owner(self.peer, self.here), (1007, 0))
            fallback.assert_called_once()


class TestDiagReply(unittest.TestCase):
    def test_only_a_complete_matching_kernel_reply_names_an_owner(self):
        wanted = struct.pack("!HH", 41000, 8770) + socket.inet_pton(socket.AF_INET, "127.0.0.1").ljust(16, b"\0") * 2 + struct.pack("=I", 0) + b"\xff" * 8
        payload = struct.pack("=BBBB", socket.AF_INET, 1, 0, 0) + wanted + struct.pack("=IIIII", 0, 0, 0, 1007, 12345)
        attribute = struct.pack("=HHQ", 12, 21, 77)
        reply = struct.pack("=IHHII", 16 + len(payload) + len(attribute), 20, 0, 1, 0) + payload + attribute
        wrong_tuple = bytearray(reply)
        wrong_tuple[20:22] = struct.pack("!H", 41001)
        malformed_attribute = bytearray(reply)
        malformed_attribute[88:90] = struct.pack("=H", 0)
        oversized = bytearray(reply)
        oversized[:4] = struct.pack("=I", len(reply) + 1)
        for packet, sender, expected in ((reply, (0, 0), (1007, 77)), (reply, (123, 0), None),
                                          (reply[:20], (0, 0), None), (wrong_tuple, (0, 0), None),
                                          (malformed_attribute, (0, 0), None), (oversized, (0, 0), None)):
            with self.subTest(packet=packet, sender=sender):
                with mock.patch.object(callers.socket, "socket") as factory:
                    factory.return_value.__enter__.return_value.recvfrom.return_value = (packet, sender)
                    self.assertEqual(callers._diag_owner(socket.AF_INET, wanted), expected)


class TestWhoIsAllowed(unittest.TestCase):
    def allowed(self, uid, groups=(), administrator=False, group=0, accounts=("root", "mios-ai")):
        account = mock.Mock(pw_name="mios-editor" if uid == 1006 else f"name-{uid}", pw_gid=uid)
        with mock.patch.object(callers, "OWN_UID", -1), mock.patch.object(callers, "_policy", lambda: {
                **POLICY, "accounts": list(accounts), "keep": ["mios-editor"]}), mock.patch.object(callers.pwd, "getpwuid", lambda _uid: account), \
                mock.patch.object(callers.os, "getgrouplist", lambda *_: list(groups)), \
                mock.patch.object(callers.grp, "getgrnam", lambda _name: mock.Mock(gr_gid=10)), \
                mock.patch.object(callers, "_administrator", lambda _uid: administrator):
            return callers.may_use_tools(uid, group)

    def test_people_need_postgresql_and_the_admin_group(self):
        self.assertIs(self.allowed(1007, groups=[10], administrator=True), True)
        self.assertIs(self.allowed(1007, groups=[10], administrator=False), False)
        for says in (None, False):      # every program can write to PostgreSQL, or stop it
            self.assertIs(self.allowed(1000, groups=[10], administrator=says), True, "the owner is never locked out of their own machine")
            self.assertIs(self.allowed(1000, groups=[1000], administrator=says), False, "not an administrator of this machine")
        self.assertIs(self.allowed(1006, groups=[1006], administrator=True), False,
                      "mios-editor made itself an administrator in PostgreSQL")
        self.assertIsNone(self.allowed(1007, groups=[10], administrator=None), "no answer from PostgreSQL is not a yes")
        self.assertIs(self.allowed(1006, groups=[10], administrator=True), False,
                      "the login of the cloud machines is in the admin group on one machine, and made itself an administrator")

    def test_services_are_named_and_need_no_database(self):
        self.assertIs(self.allowed(850, accounts=["name-850"], administrator=None), True)
        self.assertIs(self.allowed(851, accounts=["name-850"]), False)

    def test_a_forwarder_of_root_speaks_for_nobody(self):
        with mock.patch.object(callers.os, "stat", lambda path: mock.Mock(st_ino=77 if "tailscaled" in path else 0)):
            self.assertIs(self.allowed(0, group=77, accounts=["name-0"]), False)
            self.assertIs(self.allowed(0, group=78, accounts=["name-0"]), True)
        with mock.patch.object(callers.os, "stat", lambda path: mock.Mock(st_ino=1 if path == "/sys/fs/cgroup//" else 0)):
            self.assertIs(self.allowed(0, group=1, accounts=["name-0"]), True)
            with mock.patch.dict(POLICY, forwarders=["/"]):         # a Windows program, through the relay of WSL
                self.assertIs(self.allowed(0, group=1, accounts=["name-0"]), False)

    def test_a_database_that_is_down_gives_no_answer(self):
        with socket.create_server(("127.0.0.1", 0)) as closed:
            port = closed.getsockname()[1]
        with mock.patch.object(callers, "_policy", return_value={"shared": False}), mock.patch.dict(os.environ, MIOS_PORTS_PGVECTOR=str(port)), mock.patch.object(callers._pg().mios_db_login, "FOLDER", "/none"):
            self.assertIsNone(callers._administrator(1000))

    def test_once_the_machines_share_their_people_the_portal_is_asked(self):
        class Portal(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                uid = self.path.partition("/portal/administrator?uid=")[2]
                self.send_response(200 if uid in ("2001", "2002") else 503)
                self.end_headers()
                self.wfile.write(json.dumps({"admin": uid == "2001"}).encode())

            def log_message(self, *_):
                pass
        with http.server.HTTPServer(("127.0.0.1", 0), Portal) as portal:
            threading.Thread(target=portal.serve_forever, daemon=True).start()
            policy = {**POLICY, "shared": True, "portal": f"http://127.0.0.1:{portal.server_port}", "portal_wait_s": 1}
            with mock.patch.object(callers, "_policy", lambda: policy), mock.patch.object(callers, "_pg", side_effect=AssertionError("this machine's own database")):
                self.assertEqual([callers._administrator(uid) for uid in (2001, 2002, 2003)], [True, False, None])
            portal.shutdown()
        with mock.patch.object(callers, "_policy", lambda: policy):
            self.assertIsNone(callers._administrator(2001), "no answer is not a yes")
            self.assertIs(callers._administrator(1000), True, "the owner's own tools need no other machine")

    def test_a_restarting_portal_gets_portal_wait_s_and_is_named(self):
        """The Portal restarts: tool callers wait for it instead of hearing that PostgreSQL is down."""
        class Portal(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.end_headers()
                self.wfile.write(json.dumps({"admin": True}).encode())

            def log_message(self, *_):
                pass
        with socket.create_server(("127.0.0.1", 0)) as closed:
            port = closed.getsockname()[1]
        policy = {**POLICY, "shared": True, "portal": f"http://127.0.0.1:{port}", "portal_wait_s": 4}

        def start_later():
            time.sleep(1.2)
            server = http.server.HTTPServer(("127.0.0.1", port), Portal)
            started.append(server)
            server.serve_forever()
        started = []
        threading.Thread(target=start_later, daemon=True).start()
        try:
            with mock.patch.object(callers, "_policy", lambda: policy):
                begun = time.monotonic()
                self.assertIs(callers._administrator(2001), True, "the Portal answered within portal_wait_s")
                self.assertGreater(time.monotonic() - begun, 1)
        finally:
            for server in started:
                server.shutdown()
                server.server_close()
        seen = []
        callers.unanswered.set(seen)
        with mock.patch.object(callers, "_policy", lambda: {**policy, "portal_wait_s": 1}):
            self.assertIsNone(callers._administrator(2001), "a Portal that never answers is no yes")
        self.assertEqual(seen, ["portal"], "it was the Portal that did not answer, not PostgreSQL")

    def test_without_portal_wait_the_first_silence_is_final(self):
        with socket.create_server(("127.0.0.1", 0)) as closed:
            port = closed.getsockname()[1]
        seen = []
        callers.unanswered.set(seen)
        with mock.patch.object(callers, "_policy", lambda: {**POLICY, "shared": True, "portal": f"http://127.0.0.1:{port}", "portal_wait_s": 0}):
            begun = time.monotonic()
            self.assertIsNone(callers._administrator(2001))
            self.assertLess(time.monotonic() - begun, 0.5, "no wait asked, none taken")
        self.assertEqual(seen, ["portal"])

    def test_the_refusal_names_what_did_not_answer(self):
        import asyncio
        for silent, words in ((False, b"PostgreSQL does not answer"), (True, b"the MiOS Portal does not answer")):
            sent = []

            async def send(message):
                sent.append(message)
            asyncio.run(callers.LocalCallers.refuse({"type": "http"}, send, 503, silent))
            self.assertEqual(sent[0]["status"], 503, "still refused")
            self.assertIn(words, sent[1]["body"])
            other = b"PostgreSQL" if silent else b"Portal"
            self.assertNotIn(other, sent[1]["body"])

    def test_the_vendor_list_has_the_services_and_not_mios_editor(self):
        import tomllib
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
            data = tomllib.load(f)
        policy = data["security"]["local_callers"]
        self.assertLessEqual({"mios-ai", "mios-open-webui", "mios-mcp-gateway"}, set(policy["accounts"]))
        self.assertFalse({"mios-editor", "agent", "nobody"} & set(policy["accounts"]))
        self.assertIn("mios-editor", data["accounts"]["keep"])
        for unit in ("mios-mcp.service", "mios-agent-pipe.service"):
            self.assertIn(data["units"][unit]["Service"]["User"], policy["accounts"])
        self.assertIn("mios-ai-legacy-forward.service", policy["forwarders"], "socat runs as root for every caller")
        self.assertIn("mios-open-webui", policy["front_ends"], "Open WebUI acts for the people signed in to it")
        self.assertLessEqual(set(policy["front_ends"]), set(policy["accounts"]))

    def test_only_files_of_root_say_who_is_allowed(self):
        import mios_db_config
        with tempfile.TemporaryDirectory() as tmp:
            for tier, name in (("HOST", "root's"), ("USER", "someone's")):
                Path(tmp, tier).write_text(f'[security.local_callers]\naccounts = ["{name}"]\n')
            with mock.patch.dict(os.environ, {f"MIOS_{tier}_TOML": f"{tmp}/{tier}" for tier in ("HOST", "USER")}), \
                    mock.patch.object(mios_db_config, "is_db_authoritative", lambda: True), \
                    mock.patch.object(mios_db_config, "load_db_config", lambda: {
                        "security": {"local_callers": {"accounts": ["mios-editor"]}}}):
                callers._policy.cache_clear()
                self.assertEqual(callers._policy()["accounts"], ["root's"])
        callers._policy.cache_clear()


class TestServers(unittest.TestCase):
    def mcp_server(self):
        """What mios-mcp-server starts for HTTP, with a small MCP server behind it."""
        from starlette.applications import Starlette
        from starlette.routing import Mount
        async def handler(scope, receive, send):
            await JSONResponse({"served": scope["path"]}, headers={"Mcp-Session-Id": "s1"})(scope, receive, send)
        app = Starlette(routes=[Mount("/", app=handler)])
        started = {}
        with mock.patch.object(uvicorn, "run", lambda app, **kwargs: started.update(app=app, kwargs=kwargs)):
            load("mios-mcp-server")._serve_http(mock.Mock(streamable_http_app=lambda **_: app), 1)
        return started

    def desktop_server(self):
        started = {}
        with mock.patch.object(uvicorn, "run", lambda app, **kwargs: started.update(app=app, kwargs=kwargs)):
            load("mios-computer-use-server").main()
        return started

    def port(self, started):
        return serve(self, started["app"], **{k: v for k, v in started["kwargs"].items() if k not in ("host", "port")})

    def test_the_mcp_servers_refuse_an_account_that_is_not_allowed(self):
        ports = {"control": self.port(self.mcp_server()), "desktop": self.port(self.desktop_server())}
        body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
        for name, port in ports.items():
            self.assertEqual(ask(port, "POST", "/mcp", body)[0], 200, f"{name}: an allowed account")
        stranger(self)
        for name, port in ports.items():
            for path in ("/mcp", "/health", "/a2a", "/input/click"):
                for method in METHODS:
                    for headers in ({}, FORGED, {"Mcp-Session-Id": "s1", "Accept": "text/event-stream"}):
                        self.assertEqual(ask(port, method, path, "{}", **headers)[0], 401, (name, method, path, headers))

    def test_no_web_page_operates_the_desktop(self):
        """The owner's browser runs as the owner, so the account alone does not tell a page from the owner's program."""
        done, started = [], {}
        server = load("mios-computer-use-server")

        async def run(*args):
            done.append(args)
            return {"ok": True}
        with mock.patch.object(uvicorn, "run", lambda app, **kwargs: started.update(app=app, kwargs=kwargs)):
            server.main()
        server._call_tool = server._run_json = run
        port = self.port(started)
        call = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "cu.type", "arguments": {}}})
        requests = [("POST", "/input/type", '{"text": "x"}'), ("POST", "/window/focus", "{}"), ("POST", "/mcp", call),
                    ("GET", "/windows", None)]
        for label, headers in {"another site": {"Origin": "https://evil.example"}, "a sandboxed frame": {"Origin": "null"},
                               "a name that points here": {"Host": f"evil.example:{port}", "Origin": f"http://evil.example:{port}"},
                               "the same without an Origin": {"Host": f"evil.example:{port}"},
                               "a broken address": {"Origin": "http://[x"}}.items():
            for method, path, body in requests:         # text/plain: a browser sends that without asking first
                self.assertEqual(ask(port, method, path, body, Content_Type="text/plain", **headers)[0], 403, (label, path))
        self.assertEqual(done, [])
        for headers in ({}, {"Host": f"localhost:{port}"}, {"Origin": "http://localhost:8200"}):
            for method, path, body in requests:
                self.assertEqual(ask(port, method, path, body, **headers)[0], 200, (headers, path))
        self.assertEqual(len(done), 12)
        loop = (ROOT / "usr/share/mios/windows/mios-oscontrol-server.ps1").read_text(encoding="utf-8-sig").split("while ($listener.IsListening)")[1]
        first = loop[:loop.index("elseif")]     # every request of the Windows desktop server asks this before anything else
        self.assertRegex(first, r"if \(\$ctx\.Request\.Headers\['Origin'\] -or \$ctx\.Request\.Headers\['Sec-Fetch-Site'\]\) \{\s+Write-JsonResponse \$ctx 403")

    def test_a_session_stays_with_the_account_that_opened_it(self):
        port = self.port(self.mcp_server())
        sealed = ask(port, "POST", "/mcp", "{}")[1]["mcp-session-id"]
        self.assertNotEqual(sealed, "s1")
        for method in ("POST", "GET", "DELETE"):
            self.assertEqual(ask(port, method, "/mcp", "{}", Mcp_Session_Id=sealed)[0], 200)
            self.assertEqual(ask(port, method, "/mcp", "{}", Mcp_Session_Id="s1")[0], 404)
            with mock.patch.object(callers, "owner", lambda *_: (ME + 1, 0)), mock.patch.object(
                    callers, "may_use_tools", lambda *_: True):       # allowed too, but somebody else
                self.assertEqual(ask(port, method, "/mcp", "{}", Mcp_Session_Id=sealed)[0], 404)

    def test_agent_pipe_runs_no_tool_for_an_account_that_is_not_allowed(self):
        import test_mios_portal as live
        with live._LiveAgentPipe() as pipe:
            call = json.dumps({"tool": "no_such_tool", "args": {}})
            self.assertEqual(ask(pipe.local, "POST", "/v1/dispatch", call, Content_Type="application/json")[0], 200,
                             "an allowed account")
            stranger(self)
            for method, path in (("POST", "/v1/dispatch"), ("POST", "/v1/chat/completions"), ("POST", "/a2a"), ("POST", "/skills/run"),
                                 ("GET", "/v1/verbs"), ("GET", "/portal/config"), ("POST", "/portal/login"), ("GET", "/")):
                for headers in ({}, FORGED):
                    self.assertEqual(ask(pipe.local, method, path, call, **headers)[0], 401, (method, path))
            self.assertEqual(pipe.ask(pipe.local, "ws:/v1/events/ws")[0], 403, "a websocket")
            self.assertEqual(json.loads(ask(pipe.local, "GET", "/portal/session")[2]), {"signed_in": False},
                             "services still ask who is signed in")
            cookie = pipe.sign_in()
            self.assertEqual(pipe.ask(pipe.tailnet, "/v1", Cookie=cookie)[0], 200, "the signed-in way stays open to everyone")

    def test_a_front_end_names_the_person_it_serves(self):
        """Open WebUI is one allowed account for everyone signed in to it: its tool call that names nobody is refused,
        one that names its person runs, and every other allowed account is served as before."""
        import test_mios_portal as live
        call = json.dumps({"tool": "no_such_tool", "args": {}})
        person = {"X_OpenWebUI_User_Id": "u1", "X_OpenWebUI_User_Name": "Pat", "X_OpenWebUI_User_Email": "pat@example.test"}
        with live._LiveAgentPipe() as pipe:
            with mock.patch.object(callers, "acts_for_people", lambda uid: uid == ME):
                status, _, body = ask(pipe.local, "POST", "/v1/dispatch", call, Content_Type="application/json")
                self.assertEqual(status, 403)
                self.assertIn("did not say who is signed in", json.loads(body)["stderr"])
                status, _, body = ask(pipe.local, "POST", "/v1/dispatch", call, Content_Type="application/json", **person)
                self.assertEqual(status, 200, body)
                self.assertIn("unknown verb", json.loads(body)["stderr"], "it reached the dispatcher")
            self.assertEqual(ask(pipe.local, "POST", "/v1/dispatch", call, Content_Type="application/json")[0], 200)
        stranger(self, {**POLICY, "front_ends": ["somebody"]})
        with mock.patch.object(callers.pwd, "getpwuid", lambda uid: mock.Mock(pw_name="somebody")):
            self.assertTrue(callers.acts_for_people(817))
        with mock.patch.object(callers.pwd, "getpwuid", side_effect=KeyError):
            self.assertFalse(callers.acts_for_people(817))

    def test_a_program_that_may_use_the_tools_cannot_operate_the_desktop(self):
        """The gateway says so to MiOS-MCP, and agent-pipe, which knows every name of a tool, refuses the call."""
        import asyncio

        import httpx2
        import mios_dispatch
        import test_mios_portal as live
        from mcp.client import Client
        from mcp.client.streamable_http import streamable_http_client
        from mios_pipe.routing import toolcatalogue
        reached = []

        async def run(tool, args, **_):
            reached.append(tool)
            return {"success": True, "output": ""}

        async def calls(port, headers):
            async with httpx2.AsyncClient(headers=headers, timeout=20) as http, Client(streamable_http_client(
                    f"http://127.0.0.1:{port}/mcp", http_client=http)) as client:
                return [(await client.call_tool(tool, args)).content[0].text for tool, args in (
                    ("linux_desktop_click", {"x": 1, "y": 1}), ("cu_type()", {"text": "x"}), ("`pc_key`", {"key": "x"}),
                    ("linux_input", {"action": "type", "text": "x"}), ("linux_input", {"action": "screenshot"}),
                    ("system_status", {}))]
        free = {**toolcatalogue._cfg(), "require_approval": False}      # as the owner set it on every machine
        with live._LiveAgentPipe() as pipe, mock.patch.object(mios_dispatch, "_dispatch_bounded", run), \
                mock.patch.object(toolcatalogue, "_cfg", lambda: free), mock.patch.dict(
                os.environ, {"MIOS_AGENT_PIPE_URL": f"http://127.0.0.1:{pipe.local}", "MIOS_MCP_TOOLS_CACHE": f"{pipe.tmp.name}/tools"}):
            server, started = load("mios-mcp-server"), {}
            with mock.patch.object(uvicorn, "run", lambda app, **kwargs: started.update(app=app, kwargs={**kwargs, "lifespan": "on"})):
                server._serve_http(server._sdk_server(http=True), 1)
            port = self.port(started)
            answers = asyncio.run(calls(port, {"Mios-Without": "desktop"}))
            self.assertEqual(["not operate the desktop" in answer for answer in answers], [True] * 4 + [False] * 2, answers)
            self.assertEqual(reached, ["linux_input", "system_status"])
            reached.clear()
            asyncio.run(calls(port, {}))
            self.assertEqual(reached, ["cu_click", "cu_type", "pc_key", "linux_input", "linux_input", "system_status"],
                             "the owner's own programs on this machine")

    def test_every_address_that_asks_the_chat_address_passes_the_refusal_on(self):
        """/v1/responses and /a2a ask /v1/chat/completions themselves, for a caller here or on another machine."""
        import asyncio

        import mios_dispatch
        import test_mios_portal as live
        from mios_pipe.federation import a2a
        from mios_pipe.routing import chat, toolcatalogue
        reached = []

        async def run(tool, args, **_):
            reached.append(tool)
            return {"success": True, "output": ""}
        free = {**toolcatalogue._cfg(), "require_approval": False}
        with live._LiveAgentPipe() as pipe, mock.patch.object(mios_dispatch, "_dispatch_bounded", run), \
                mock.patch.object(toolcatalogue, "_cfg", lambda: free):
            async def turn(_request):
                done = await mios_dispatch._dispatch_mios_verb_live("cu_click", {"x": 1, "y": 1})
                return JSONResponse({"choices": [{"message": {"role": "assistant", "content": done.get("stderr") or "clicked"},
                                                  "finish_reason": "stop"}]})
            message = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "message/send", "params": {"message": {
                "role": "ROLE_USER", "messageId": "m1", "parts": [{"text": "click"}]}}})
            question = {"model": "mios-ai", "input": "click"}
            with mock.patch.object(chat, "chat_completions_logic", turn), mock.patch.object(a2a, "PORT", pipe.local), \
                    mock.patch.object(chat, "agent_pipe_port", lambda: pipe.local):
                for path, body in (("/v1/chat/completions", json.dumps({"model": "mios-ai", "messages": [{"role": "user", "content": "click"}]})),
                                   ("/v1/responses", json.dumps(question)),
                                   ("/v1/responses", json.dumps({**question, "stream": True})), ("/a2a", message)):
                    for held in ({"Mios_Without": "desktop"}, {}):
                        reached.clear()
                        got = pipe.ask(pipe.local, path, "POST", body, Content_Type="application/json", **held)
                        self.assertEqual((got[0], reached), (200, [] if held else ["cu_click"]), (path, held, got[2][:300]))

        seen = []       # a signed-in request of another machine says it too, and a second header takes nothing back

        async def app(_scope, _receive, _send):
            seen.append(callers.passed_on())
        for lines in ([b"desktop"], [b"desktop", b""], []):
            asyncio.run(callers.LocalCallers(app)({"type": "http", "path": "/a2a", "mios_tailnet": True, "headers": [
                (b"mios-without", line) for line in lines]}, None, None))
        self.assertEqual(["desktop" in one.get("mios-without", "") for one in seen], [True, True, False])

    def test_the_unix_socket_names_its_caller_too(self):
        served = []

        async def app(scope, receive, send):
            served.append(scope["type"])
            await JSONResponse({})(scope, receive, send)
        stranger(self, {**POLICY, "accounts": ["850"]})

        def status(**scope):
            import asyncio
            sent = []

            async def send(message):
                sent.append(message)
            asyncio.run(callers.LocalCallers(app)({"type": "http", "method": "POST", "path": "/v1/dispatch", "headers": [],
                                                   "server": ("/run/x.sock", None), "client": None, **scope}, None, send))
            return sent[0].get("status", sent[0].get("code"))
        with mock.patch.object(callers.pwd, "getpwuid", side_effect=KeyError):
            self.assertEqual(status(peercred=(1, 850, 850)), 200)
            self.assertEqual(status(peercred=(1, 1006, 1006)), 401)
            self.assertEqual(status(), 401, "no credentials")
            self.assertEqual(status(type="websocket"), 1008)
        self.assertEqual(served, ["http"])

    def test_an_open_stream_ends_soon_after_the_account_loses_access(self):
        import asyncio

        async def app(scope, receive, send):
            await send({"type": "http.response.start", "status": 200, "headers": [(b"content-type", b"text/event-stream")]})
            while True:
                await send({"type": "http.response.body", "body": b"data: x\n\n", "more_body": True})
                await asyncio.sleep(0.2)
        port = serve(self, callers.LocalCallers(app), proxy_headers=False)
        for method in ("GET", "POST"):
            for label, now in (("switched off", lambda *_: False), ("the database is down", lambda *_: None),
                               ("the database hangs", lambda *_: time.sleep(8))):
                connection = http.client.HTTPConnection("127.0.0.1", port, timeout=20)
                connection.request(method, "/mcp", "{}")
                answer = connection.getresponse()
                self.assertEqual(answer.read(9), b"data: x\n\n")
                with mock.patch.object(callers, "may_use_tools", now):
                    began = time.monotonic()
                    while answer.read(9):
                        self.assertLess(time.monotonic() - began, 5, (method, label))
                connection.close()

    def test_wrong_passwords_count_against_the_account_that_sends_them(self):
        scope = {"mios_peer": ("127.0.0.1", 5), "server": ("127.0.0.1", 8730)}
        for found, want in (((1006, 0), "uid 1006"), ((0, 0), "100.64.0.9"), (None, "127.0.0.1")):
            with mock.patch.object(callers, "owner", lambda *_, found=found: found):
                self.assertEqual(callers.counted_as(scope, "100.64.0.9"), want)


if __name__ == "__main__":
    unittest.main()
