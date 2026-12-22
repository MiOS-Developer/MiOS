#!/usr/bin/env python3
# AI-hint: Hermetic proof that people sign in to Open WebUI only through MiOS: mios-owui-signin adds the secret trusted header for the person the Portal's session names, only on Open WebUI's own page, removes every copy a client sends, keeps the Portal's cookie from Open WebUI, and clears a browser's Open WebUI login when another person is there.
# AI-related: src/mios-rs/mios-runtime/src/port/mios_owui_signin.rs, tools/lib/miosd.sh, usr/share/mios/mios.toml
"""WHEN somebody opens Open WebUI THE SYSTEM SHALL sign in the person MiOS knows there, and nobody else.

The program runs with this checkout's mios.toml; Open WebUI and the Portal are stand-ins on loopback. The kernel names
nobody here, because its answer is this machine's own: the module's Rust tests give it one. Nothing live is reached."""
from __future__ import annotations

import http.client
import http.server
import json
import os
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
HEADER = "X-MiOS-Signin-" + "cd" * 16
MARK = "mios_owui_person"


class Answer:
    def __init__(self, response, body):
        self.status_code, self.headers, self.body = response.status, response.headers, body

    def json(self):
        return json.loads(self.body)


class SignIn:
    """The program between these stand-ins, on ports of its own."""

    def __init__(self, folder, header, owui, portal, tailnet_portal=None):
        # Port numbers that are free now; the program takes them once these sockets are closed.
        held = [socket.create_server(("127.0.0.1", 0)) for _ in range(3)]
        spare, self.port, self.tailnet_port = (s.getsockname()[1] for s in held)
        ports = {"open_webui": self.port, "open_webui_tailnet": self.tailnet_port, "open_webui_app": owui.port,
                 "agent_pipe": portal.port, "portal_tailnet": tailnet_portal.port if tailnet_portal else spare}
        # Nobody of this test's own account, so that the kernel's answer signs nobody in.
        (folder / "people.json").write_text(json.dumps({str(os.getuid() + 1): "user@localhost"}))
        # The categories set the ports, and the last one by name wins.
        (folder / "host.toml").write_text(
            f"[owui.accounts]\nlisten = '127.0.0.1'\npeople_map = '{folder / 'people.json'}'\n"
            "[ports.categories.zz_test]\nmembers = []\n[ports.categories.zz_test.pinned]\n"
            + "".join(f"{name} = {number}\n" for name, number in ports.items()))
        env = {k: v for k, v in os.environ.items()
               if not k.startswith("MIOS_") or k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR")}
        env.pop("CREDENTIALS_DIRECTORY", None)
        env.update(MIOS_TOML_ROOT=str(ROOT), MIOS_VENDOR_TOML=str(ROOT / "usr/share/mios/mios.toml"),
                   MIOS_HOST_TOML=str(folder / "host.toml"))
        if header:
            (folder / "open-webui-signin").write_text(f"WEBUI_AUTH_TRUSTED_EMAIL_HEADER={header}\n")
            env["CREDENTIALS_DIRECTORY"] = str(folder)
        for s in held:
            s.close()
        self.log = (folder / "log").open("w+")
        self.process = subprocess.Popen([ROOT / "tools/lib/miosd.sh", "mios-owui-signin"], env=env,
                                        stdin=subprocess.DEVNULL, stdout=self.log, stderr=self.log)
        until = time.monotonic() + 30
        while not (self.listens(self.port) and self.listens(self.tailnet_port)):
            if self.process.poll() is not None or time.monotonic() > until:
                self.close()
                self.log.seek(0)
                said = self.log.read()
                self.log.close()
                if self.process.returncode == 127:
                    raise unittest.SkipTest(said.strip())
                raise AssertionError(f"mios-owui-signin did not start: {said}")
            time.sleep(0.02)

    @staticmethod
    def listens(port):
        try:
            socket.create_connection(("127.0.0.1", port), 1).close()
            return True
        except OSError:
            return False

    def close(self):
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(15)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()

    def ask(self, port, method, path, headers, content=None):
        """The answer to one request with exactly these headers."""
        client = http.client.HTTPConnection("127.0.0.1", port, timeout=20)
        try:
            client.putrequest(method, path, skip_host=True, skip_accept_encoding=True)
            for name, value in headers.items():
                client.putheader(name, value)
            if content is not None:
                client.putheader("Content-Length", str(len(content)))
            client.endheaders(content)
            response = client.getresponse()
            return Answer(response, response.read())
        finally:
            client.close()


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
        self.port = self.server.server_address[1]
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


def portal_reply(path, headers):
    if "mios_portal=good" in headers.get("cookie", ""):
        return 200, {"signed_in": True, "user": "ana", "admin": False}, []
    if "mios_portal=bo" in headers.get("cookie", ""):
        return 200, {"signed_in": True, "user": "bo", "admin": False}, []
    return 401, {"signed_in": False}, []


def owui_reply(path, headers):
    return 200, {"token": "t", "email": headers.get(HEADER.lower(), "")}, [("Set-Cookie", "token=t; Path=/")]


class SignInThroughMiOS(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp(prefix="owui-signin-", dir=os.environ.get("TMPDIR")))
        self.addCleanup(shutil.rmtree, self.dir, True)
        self.portal, self.owui = Recorder(portal_reply), Recorder(owui_reply)
        self.addCleanup(self.portal.close)
        self.addCleanup(self.owui.close)
        self.start(HEADER)

    def start(self, header):
        self.app = SignIn(self.dir, header, self.owui, self.portal)
        self.addCleanup(self.app.log.close)
        self.addCleanup(self.app.close)

    def ask(self, method, path, headers=None, content=None):
        return self.app.ask(self.app.port, method, path, {"host": "localhost:8200", **(headers or {})}, content)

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

    def test_a_path_reaches_open_webui_as_the_client_wrote_it(self):
        self.ask("GET", "/api/v1/files/a%2Fb%23c/content?name=x%26y")
        self.assertEqual(self.owui.seen[-1]["path"], "/api/v1/files/a%2Fb%23c/content?name=x%26y")

    def test_an_account_that_is_no_person_signs_nobody_in(self):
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
        cookies = [c for c in first.headers.get_all("set-cookie") if c.startswith(MARK + "=")]
        self.assertEqual(len(cookies), 1)
        mark = cookies[0].split(";")[0]
        again = self.ask("GET", "/", {**page, "cookie": f"mios_portal=good; {mark}"})
        self.assertIsNone(again.headers.get("clear-site-data"), "the same person keeps the login")
        other = self.ask("GET", "/", {**page, "cookie": f"mios_portal=bo; {mark}"})
        self.assertEqual(other.headers.get("clear-site-data"), '"storage"')

    def test_without_the_secret_header_everything_passes_on_as_before(self):
        self.app.close()
        self.start("")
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
        for stand_in in (self.portal, self.owui, self.tailnet):
            self.addCleanup(stand_in.close)
        self.dir = Path(tempfile.mkdtemp(prefix="owui-signin-", dir=os.environ.get("TMPDIR")))
        self.addCleanup(shutil.rmtree, self.dir, True)
        data = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        self.paths = data["owui"]["accounts"]["tailnet_portal_paths"]
        self.app = SignIn(self.dir, HEADER, self.owui, self.portal, self.tailnet)
        self.addCleanup(self.app.log.close)
        self.addCleanup(self.app.close)

    def ask(self, method, path, headers=None, content=None):
        own = {"host": "open-webui.example.ts.net", **(headers or {})}
        return self.app.ask(self.app.tailnet_port, method, path, own, content)

    def test_without_the_portals_sign_in_nothing_reaches_open_webui(self):
        page = self.ask("GET", "/", {"accept": "text/html"})
        self.assertEqual((page.status_code, page.headers.get("location")), (303, "/login"))
        for path in ("/api/v1/chats/", "/api/v1/users/", "/ollama/api/tags", "/openai/models"):
            self.assertEqual(self.ask("GET", path).status_code, 401, path)
        own = {"origin": "https://open-webui.example.ts.net", "content-type": "application/json"}
        self.assertEqual(self.ask("POST", "/api/v1/auths/signin", own, b"{}").status_code, 401)
        self.assertEqual(self.owui.seen, [], "Open WebUI never sees a request without the Portal's sign-in")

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
        upgrade = {"connection": "Upgrade", "upgrade": "websocket", "sec-websocket-version": "13",
                   "sec-websocket-key": "AAAAAAAAAAAAAAAAAAAAAA=="}
        answer = self.ask("GET", "/ws/socket.io/?EIO=4&transport=websocket", upgrade)
        self.assertEqual(answer.status_code, 403)
        self.assertEqual(self.owui.seen, [])

    def test_the_shared_name_leads_to_this_listener(self):
        data = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        route = data["tailscale"]["serve"]["routes"]["open_webui"]
        self.assertEqual((route["upstream"], route["require_auth"]), ("open_webui_tailnet", True))
        self.assertIn("/", route["auth_probe_paths"])
        self.assertIn("ws:/ws/socket.io/", route["auth_probe_paths"])
        self.assertEqual(data["tailscale"]["services"]["open-webui"]["routes"], ["open_webui"])
        self.assertIn("open_webui_tailnet", data["ports"]["categories"]["webui"]["members"])
        self.assertIn("open_webui_tailnet", data["urls"]["non_addressable"])
        # The other tests of this class reach the listener and the Portal at [ports].open_webui_tailnet and
        # portal_tailnet.
        # None of the Portal's pages is a path of Open WebUI's own.
        for path in self.paths:
            self.assertFalse(path.startswith(("/api/", "/ws/", "/ollama/", "/openai/", "/static/")), path)


if __name__ == "__main__":
    unittest.main()
