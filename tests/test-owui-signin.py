#!/usr/bin/env python3
# AI-hint: Hermetic proof that people sign in to Open WebUI only through MiOS: mios-owui-signin adds the secret trusted header for the person the Portal's session or the kernel names, only on Open WebUI's own page, removes every copy a client sends, keeps the Portal's cookie from Open WebUI, and clears a browser's Open WebUI login when another person is there.
# AI-related: usr/libexec/mios/mios-owui-signin, usr/lib/mios/mios_owui_accounts.py, usr/lib/mios/mios_callers.py, usr/share/mios/mios.toml
"""WHEN somebody opens Open WebUI THE SYSTEM SHALL sign in the person MiOS knows there, and nobody else.

Open WebUI and the Portal are stand-ins on loopback; the kernel's answer is given. Nothing live is reached."""
from __future__ import annotations

import asyncio
import http.server
import importlib.machinery
import importlib.util
import json
import os
import shutil
import sys
import tempfile
import threading
import tomllib
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
if importlib.util.find_spec("httpx") is None or importlib.util.find_spec("starlette") is None:
    python = "/usr/lib/mios/agents/.venv/bin/python3"
    if os.path.realpath(python) == os.path.realpath(sys.executable) or not os.access(python, os.X_OK):
        raise SystemExit(f"{python} is required")
    os.execv(python, [python, *sys.argv])
import httpx  # noqa: E402

HEADER = "X-MiOS-Signin-" + "cd" * 16


def gate_module():
    loader = importlib.machinery.SourceFileLoader("mios_owui_signin", str(ROOT / "usr/libexec/mios/mios-owui-signin"))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
    loader.exec_module(module)
    return module


class Recorder:
    """A loopback HTTP server that keeps every request and answers with reply(path, headers)."""

    def __init__(self, reply):
        self.seen, fake = [], self

        class Handler(http.server.BaseHTTPRequestHandler):
            def answer(self):
                size = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(size) if size else b""
                fake.seen.append({"method": self.command, "path": self.path, "body": body,
                                  "headers": {k.lower(): v for k, v in self.headers.items()}})
                status, payload, extra = reply(self.path, {k.lower(): v for k, v in self.headers.items()})
                raw = json.dumps(payload).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                for k, v in extra:
                    self.send_header(k, v)
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)
            do_GET = do_POST = answer

            def log_message(self, *_):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


def portal_reply(path, headers):
    if "mios_portal=good" in headers.get("cookie", ""):
        return 200, {"signed_in": True, "user": "ana", "admin": False}, []
    return 401, {"signed_in": False}, []


def owui_reply(path, headers):
    return 200, {"token": "t", "email": headers.get(HEADER.lower(), "")}, [("Set-Cookie", "token=t; Path=/")]


class SignInThroughMiOS(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp(prefix="owui-signin-", dir=os.environ.get("TMPDIR")))
        self.addCleanup(shutil.rmtree, self.dir, True)
        (self.dir / "people.json").write_text(json.dumps({"1000": "user@localhost"}))
        self.portal, self.owui = Recorder(portal_reply), Recorder(owui_reply)
        self.gate = gate_module()
        cfg = {"email_domain": "localhost", "signin_paths": ["/api/v1/auths/signin"],
               "portal_cookies": ["mios_portal", "mios_device"], "people_map": str(self.dir / "people.json"),
               "local_hosts": ["localhost"]}
        self.app = self.gate.SignIn(cfg, HEADER, self.owui.url, self.portal.url)
        self.kernel = mock.patch.object(self.gate.mios_callers, "owner", return_value=None)
        self.kernel.start()
        self.login = mock.patch.object(self.gate, "in_own_login", return_value=True)
        self.login.start()

    def tearDown(self):
        self.login.stop()
        self.kernel.stop()
        self.portal.close()
        self.owui.close()

    def ask(self, method, path, headers=None, content=None):
        async def go():
            transport = httpx.ASGITransport(app=self.app, client=("127.0.0.1", 40000))
            async with httpx.AsyncClient(transport=transport, base_url="http://localhost:8200") as client:
                return await client.request(method, path, headers=headers or {}, content=content)
        return asyncio.run(go())

    def signin(self, headers=None):
        own = {"origin": "http://localhost:8200", "content-type": "application/json"}
        return self.ask("POST", "/api/v1/auths/signin", {**own, **(headers or {})}, b'{"email":"","password":""}')

    def test_the_portals_session_signs_its_person_in(self):
        answer = self.signin({"cookie": "mios_portal=good; token=old"})
        self.assertEqual(answer.status_code, 200)
        sent = self.owui.seen[-1]["headers"]
        self.assertEqual(sent[HEADER.lower()], "ana@localhost")
        self.assertNotIn("mios_portal", sent.get("cookie", ""), "the Portal's cookie never reaches Open WebUI")
        self.assertEqual(self.portal.seen[-1]["headers"].get("cookie"), "mios_portal=good",
                         "Open WebUI's own login never reaches the Portal")

    def test_the_kernel_names_the_owners_own_browser(self):
        with mock.patch.object(self.gate.mios_callers, "owner", return_value=(1000, 0)):
            self.assertEqual(self.signin().status_code, 200)
        self.assertEqual(self.owui.seen[-1]["headers"][HEADER.lower()], "user@localhost")

    def test_a_website_that_points_its_name_at_this_machine_is_no_open_webui(self):
        rebound = {"host": "evil.example:8200", "origin": "http://evil.example:8200"}
        with mock.patch.object(self.gate.mios_callers, "owner", return_value=(1000, 7)):
            self.assertEqual(self.signin(rebound).status_code, 401, "DNS rebinding gets no owner's login")
            self.assertEqual(self.signin({"host": "127.0.0.1:8200", "origin": "http://127.0.0.1:8200"}).status_code,
                             200, "an address of this machine is fine")
        self.assertEqual(len(self.owui.seen), 1)
        self.assertTrue(self.gate.local_name("[::1]:8200", ()))
        self.assertFalse(self.gate.local_name("", ["localhost"]))

    def test_a_service_that_runs_as_the_owner_for_others_signs_nobody_in(self):
        with mock.patch.object(self.gate.mios_callers, "owner", return_value=(1000, 7)), \
                mock.patch.object(self.gate, "in_own_login", return_value=False) as login:
            self.assertEqual(self.signin().status_code, 401)
        login.assert_called_once_with(1000, 7)
        self.assertEqual(self.owui.seen, [])

    def test_only_the_persons_own_logins_count(self):
        self.login.stop()
        self.addCleanup(self.login.start)
        root = self.dir / "cgroup"
        own = root / "user-1000.slice/user@1000.service/app.slice/app-portal.scope"
        own.mkdir(parents=True)
        service = root.parent / "system.slice/mios-forge.service"
        service.mkdir(parents=True)
        with mock.patch.object(self.gate, "CGROUPS", str(root)):
            self.assertTrue(self.gate.in_own_login(1000, own.stat().st_ino))
            self.assertTrue(self.gate.in_own_login(1000, (root / "user-1000.slice").stat().st_ino))
            self.assertFalse(self.gate.in_own_login(1000, service.stat().st_ino))
            self.assertFalse(self.gate.in_own_login(1001, own.stat().st_ino), "another person's login")
            self.assertFalse(self.gate.in_own_login(1000, 0), "no answer about the control group")

    def test_a_path_reaches_open_webui_as_the_client_wrote_it(self):
        self.ask("GET", "/api/v1/files/a%2Fb%23c/content?name=x%26y")
        self.assertEqual(self.owui.seen[-1]["path"], "/api/v1/files/a%2Fb%23c/content?name=x%26y")

    def test_an_account_that_is_no_person_signs_nobody_in(self):
        with mock.patch.object(self.gate.mios_callers, "owner", return_value=(1005, 0)):
            answer = self.signin()
        self.assertEqual(answer.status_code, 401)
        self.assertIn("Portal", answer.json()["detail"])
        self.assertEqual(self.owui.seen, [], "Open WebUI never sees the try")

    def test_a_header_a_client_sets_itself_never_reaches_open_webui(self):
        forged = {HEADER: "user@localhost", "X-MiOS-Signin-guess": "user@localhost"}
        self.assertEqual(self.signin(forged).status_code, 401, "nobody signed in: the forged header counts for nothing")
        self.ask("GET", "/api/v1/chats/", forged)
        sent = self.owui.seen[-1]["headers"]
        self.assertFalse([k for k in sent if k.startswith("x-mios-signin-")], sent)
        self.signin({**forged, "cookie": "mios_portal=good"})
        self.assertEqual(self.owui.seen[-1]["headers"][HEADER.lower()], "ana@localhost", "only MiOS's own value")

    def test_another_site_in_the_same_browser_cannot_sign_in(self):
        answer = self.signin({"cookie": "mios_portal=good", "origin": "https://evil.example"})
        self.assertEqual(answer.status_code, 403)
        self.assertEqual(self.owui.seen, [])

    def test_other_requests_pass_on_without_the_header(self):
        answer = self.ask("POST", "/api/chat/completions", {"cookie": "mios_portal=good; token=t"}, b"{}")
        self.assertEqual(answer.status_code, 200)
        sent = self.owui.seen[-1]["headers"]
        self.assertNotIn(HEADER.lower(), sent)
        self.assertEqual(sent.get("cookie"), "token=t")
        self.assertEqual(self.portal.seen, [], "no Portal question for an ordinary request")

    def test_a_browser_used_by_another_person_signs_in_again(self):
        page = {"accept": "text/html", "sec-fetch-site": "none", "cookie": "mios_portal=good"}
        first = self.ask("GET", "/", page)
        self.assertEqual(first.headers.get("clear-site-data"), '"storage"')
        mark = first.cookies.get(self.gate.MARK)
        again = self.ask("GET", "/", {**page, "cookie": f"mios_portal=good; {self.gate.MARK}={mark}"})
        self.assertIsNone(again.headers.get("clear-site-data"), "the same person keeps the login")
        with mock.patch.object(self.gate.mios_callers, "owner", return_value=(1000, 0)):
            other = self.ask("GET", "/", {"accept": "text/html", "cookie": f"{self.gate.MARK}={mark}"})
        self.assertEqual(other.headers.get("clear-site-data"), '"storage"')

    def test_without_the_secret_header_everything_passes_on_as_before(self):
        self.app = self.gate.SignIn(self.app.cfg, "", self.owui.url, self.portal.url)
        answer = self.signin({"X-MiOS-Signin-guess": "user@localhost"})
        self.assertEqual(answer.status_code, 200, "a password sign-in still reaches Open WebUI")
        self.assertFalse([k for k in self.owui.seen[-1]["headers"] if k.startswith("x-mios-signin-")])

    def test_open_webui_itself_listens_on_loopback_behind_the_sign_in(self):
        data = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        container = data["containers"]["mios-open-webui"]["Container"]
        env = container["Environment"]
        self.assertIn("HOST=${MIOS_NETWORK_LOOPBACK}", env)
        self.assertIn("PORT=${MIOS_PORTS_OPEN_WEBUI_APP:-8230}", env)
        self.assertIn("DEFAULT_USER_ROLE=${MIOS_OWUI_ACCOUNTS_DEFAULT_ROLE}", env)
        self.assertIn("ENABLE_SIGNUP=False", env)
        self.assertIn("/etc/mios/secrets/open-webui-signin.env", container["EnvironmentFile"])
        self.assertIn("open_webui_app", data["ports"]["categories"]["webui"]["members"])
        unit = data["units"]["mios-owui-signin.service"]["Service"]
        self.assertEqual(unit["LoadCredential"], "open-webui-signin:/etc/mios/secrets/open-webui-signin.env")
        self.assertEqual(unit["DynamicUser"], "yes")
        quadlet = (ROOT / "usr/share/containers/systemd/mios-open-webui.container").read_text(encoding="utf-8")
        self.assertIn("Environment=HOST=127.0.0.1", quadlet)
        self.assertIn("EnvironmentFile=/etc/mios/secrets/open-webui-signin.env", quadlet)
        self.assertNotIn("DEFAULT_USER_ROLE=admin", quadlet)


class OnTheTailnetOnlyThroughThePortal(unittest.TestCase):
    """The owner, 5 December 04:40: Open WebUI on the tailnet through its own shared name open-webui.<tailnet>, behind
    the Portal's sign-in and device approval. The tailnet's listener passes nothing to Open WebUI without a Portal
    session, hands the Portal's sign-in pages to the Portal under the same name, and never asks the kernel."""

    def setUp(self):
        self.portal, self.owui = Recorder(portal_reply), Recorder(owui_reply)
        self.tailnet = Recorder(lambda path, headers: (200, {"page": path}, [("Set-Cookie", "__Host-mios_portal=new; Path=/; Secure")]))
        self.gate = gate_module()
        data = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        self.paths = data["owui"]["accounts"]["tailnet_portal_paths"]
        cfg = {"email_domain": "localhost", "signin_paths": ["/api/v1/auths/signin"], "tailnet_portal_paths": self.paths,
               "portal_cookies": ["mios_portal", "mios_device"], "people_map": "/nonexistent", "local_hosts": ["localhost"]}
        self.app = self.gate.SignIn(cfg, HEADER, self.owui.url, self.portal.url, self.tailnet.url)
        # Whatever the kernel says (the caller is tailscaled), it names nobody here.
        self.kernel = mock.patch.object(self.gate.mios_callers, "owner", return_value=(1000, 0))
        self.kernel.start()
        self.login = mock.patch.object(self.gate, "in_own_login", return_value=True)
        self.login.start()

    def tearDown(self):
        self.login.stop()
        self.kernel.stop()
        for r in (self.portal, self.owui, self.tailnet):
            r.close()

    def ask(self, method, path, headers=None, content=None):
        async def go():
            transport = httpx.ASGITransport(app=self.app, client=("127.0.0.1", 40000))
            async with httpx.AsyncClient(transport=transport, base_url="https://open-webui.example.ts.net") as client:
                return await client.request(method, path, headers=headers or {}, content=content)
        return asyncio.run(go())

    def test_without_the_portals_sign_in_nothing_reaches_open_webui(self):
        page = self.ask("GET", "/", {"accept": "text/html"})
        self.assertEqual((page.status_code, page.headers.get("location")), (303, "/login"))
        for path in ("/api/v1/chats/", "/api/v1/users/", "/ollama/api/tags", "/openai/models"):
            self.assertEqual(self.ask("GET", path).status_code, 401, path)
        own = {"origin": "https://open-webui.example.ts.net", "content-type": "application/json"}
        self.assertEqual(self.ask("POST", "/api/v1/auths/signin", own, b"{}").status_code, 401)
        self.assertEqual(self.owui.seen, [], "Open WebUI never sees a request without the Portal's sign-in")

    def test_the_kernel_names_nobody_here(self):
        own = {"origin": "https://open-webui.example.ts.net", "content-type": "application/json"}
        self.assertEqual(self.ask("POST", "/api/v1/auths/signin", {**own, "host": "localhost"}, b"{}").status_code, 401)
        self.assertEqual(self.owui.seen, [])

    def test_a_portal_session_signs_its_person_in_here(self):
        own = {"origin": "https://open-webui.example.ts.net", "content-type": "application/json",
               "cookie": "__Host-mios_portal=good; token=t"}
        self.assertEqual(self.ask("POST", "/api/v1/auths/signin", own, b"{}").status_code, 200)
        sent = self.owui.seen[-1]["headers"]
        self.assertEqual(sent[HEADER.lower()], "ana@localhost")
        self.assertNotIn("mios_portal", sent.get("cookie", ""), "the Portal's cookie never reaches Open WebUI")
        self.assertEqual(self.ask("GET", "/api/v1/chats/", {"cookie": "__Host-mios_portal=good; token=t"}).status_code, 200)
        self.assertNotIn(HEADER.lower(), self.owui.seen[-1]["headers"])

    def test_the_portals_sign_in_pages_answer_under_this_name(self):
        self.assertIn("/portal/device", self.paths, "the sign-in without a password that the person allows")
        forwarded = {"cookie": "__Host-mios_device=d; token=t", "x-forwarded-for": "100.64.0.9",
                     "accept": "text/html"}
        answer = self.ask("POST", "/portal/device", forwarded, b"")
        self.assertEqual(answer.status_code, 200)
        got = self.tailnet.seen[-1]
        self.assertEqual((got["method"], got["path"]), ("POST", "/portal/device"))
        self.assertEqual(got["headers"].get("x-forwarded-for"), "100.64.0.9", "the Portal checks the device by it")
        self.assertEqual(got["headers"].get("host"), "open-webui.example.ts.net", "the cookie belongs to this name")
        self.assertIn("mios_device=d", got["headers"].get("cookie", ""))
        self.assertIn("__Host-mios_portal=new", answer.headers.get("set-cookie", ""))
        self.ask("GET", "/login", {"accept": "text/html"})
        self.assertEqual(self.tailnet.seen[-1]["path"], "/login")
        self.assertEqual(self.owui.seen, [], "Open WebUI never sees the Portal's pages")

    def test_a_websocket_without_the_sign_in_is_closed(self):
        from starlette.testclient import TestClient
        from starlette.websockets import WebSocketDisconnect
        client = TestClient(self.app)        # no lifespan: the service runs without one
        with self.assertRaises(WebSocketDisconnect):
            with client.websocket_connect("/ws/socket.io/?EIO=4&transport=websocket") as ws:
                ws.receive_text()

    def test_the_shared_name_leads_to_this_listener(self):
        data = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        route = data["tailscale"]["serve"]["routes"]["open_webui"]
        self.assertEqual((route["upstream"], route["require_auth"]), ("open_webui_tailnet", True))
        self.assertIn("/", route["auth_probe_paths"])
        self.assertIn("ws:/ws/socket.io/", route["auth_probe_paths"])
        # mios-tailscale-sync takes the route as it is (a public page must be one of the probes).
        loader = importlib.machinery.SourceFileLoader("tailscale_sync", str(ROOT / "usr/libexec/mios/mios-tailscale-sync"))
        sync = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
        loader.exec_module(sync)
        endpoint, why = sync._render_endpoint("open_webui", route, data["ports"], "127.0.0.1")
        self.assertEqual(why, "")
        self.assertEqual(endpoint["target"], f"http://127.0.0.1:{data['ports']['open_webui_tailnet']}")
        self.assertEqual(endpoint["public"], [f"http://127.0.0.1:{data['ports']['open_webui_tailnet']}/login"])
        self.assertEqual(data["tailscale"]["services"]["open-webui"]["routes"], ["open_webui"])
        self.assertIn("open_webui_tailnet", data["ports"]["categories"]["webui"]["members"])
        self.assertIn("open_webui_tailnet", data["urls"]["non_addressable"])
        source = (ROOT / "usr/libexec/mios/mios-owui-signin").read_text(encoding="utf-8")
        self.assertIn('data["ports"]["open_webui_tailnet"]', source)
        self.assertIn("data['ports']['portal_tailnet']", source)
        # None of the Portal's pages is a path of Open WebUI's own.
        for path in self.paths:
            self.assertFalse(path.startswith(("/api/", "/ws/", "/ollama/", "/openai/", "/static/")), path)


if __name__ == "__main__":
    unittest.main()
