#!/usr/bin/env python3
# AI-hint: Tries to break into the Portal, or to lock its owner out, through the real server: a website in the owner's browser, a program that writes to the machine's database, a copied cookie, another machine of the tailnet, a wrong clock.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/lib/mios/agent-pipe/mios_pipe/devices.py, usr/lib/mios/agent-pipe/test_mios_devices.py
import base64
import http.server
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from unittest import mock
from urllib.parse import urlencode

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import test_mios_portal as portal_tests  # noqa: E402
from test_mios_devices import HERE, Phone, allow  # noqa: E402
import mios_callers  # noqa: E402
import mios_credentials  # noqa: E402
from mios_pipe import auth  # noqa: E402
from mios_pipe.routing import portal  # noqa: E402

check = portal_tests.check
OWNER = mock.patch("mios_callers.LocalCallers.caller", staticmethod(lambda _scope: ((1000, 0), True)))


def remote(pipe, session):
    return lambda path, body, **headers: pipe.ask(pipe.tailnet, path, "POST" if body is not None else "GET", body,
                                                  Cookie=session, **{**HERE, "Origin": pipe.PORTAL, **headers})


def here(pipe):
    return lambda path, body, **headers: pipe.ask(pipe.local, path, "POST" if body is not None else "GET", body, **headers)


def website(pipe):
    """The browser runs as the owner, so the kernel takes every page in it for the owner."""
    own, port = f"http://localhost:{pipe.local}", pipe.local
    # (path, status when served): a question to the AI, a yes to a waiting tool, the events, a page
    for path, method in (("/v1/hitl/approve", "POST"), ("/v1", "GET"), ("ws:/v1/events/ws", "GET")):
        body = "{}" if method == "POST" else None

        def asked(**headers):
            return pipe.ask(port, path, method, body, **{"Host": f"localhost:{port}", **headers})[0]
        served = asked()
        for what, headers in (("a website", {"Origin": "https://evil.example"}),
                              ("a page without an address of its own", {"Origin": "null"}),
                              ("another page of this machine", {"Origin": "http://localhost:3000"}),
                              ("a website that gives its name this machine's address", {"Host": f"evil.example:{port}"}),
                              ("the same, as its own page", {"Host": f"evil.example:{port}", "Origin": f"http://evil.example:{port}"}),
                              ("a website's picture or script", {"Sec_Fetch_Site": "cross-site", "Sec_Fetch_Mode": "no-cors"})):
            got = asked(**headers)
            check(f"{what} gets nothing from {path}", got == 403 and served != 403, (got, served))
        got = {str(headers): asked(**headers) for headers in (
            {"Origin": own}, {"Host": f"127.0.0.1:{port}"}, {"Host": f"host.containers.internal:{port}"}, {"Host": f"192.168.1.40:{port}"},
            {"Host": "localhost"}, {"Origin": "moz-extension://5f9c"}, {"Sec_Fetch_Site": "cross-site", "Sec_Fetch_Mode": "navigate"})}
        check(f"the Portal's own page, programs and the browser itself still use {path}", set(got.values()) == {served}, got)


def database(pipe):
    """Until every program proves who it is to PostgreSQL, any program on the machine can write to these tables."""
    phone, thief = Phone(pipe, "100.64.4.1"), Phone(pipe, "100.64.4.2")
    number = {"n": auth._hash(phone.number)}
    mine = pipe.store.run("SELECT * FROM portal_code WHERE code_hash = :n", {"n": auth._hash(thief.number)})[0]
    pipe.store.run("UPDATE portal_code SET challenge = :c WHERE code_hash = :n", {**number, "c": mine["challenge"]})
    thief.cookie = thief.cookie.replace(thief.number, phone.number)
    with OWNER:
        page = allow(here(pipe), phone)
    got = thief.look()
    check("a program cannot put its own device behind the number on the owner's phone", got[1] == "", (got, page))
    text = base64.urlsafe_b64encode(b"\x80|9999999999999").decode() + "!!!"         # a decoder that skips "|" and "!" reads a login
    check("what the key signs for a device is no login", not portal._portal_token_ok(f"anna|{text}.{auth._signature('anna', text)[:32]}"))

    with OWNER:
        laptop = Phone(pipe, "100.64.4.3")
        allow(here(pipe), laptop)
    session = laptop.look()[1]
    row = pipe.store.run("SELECT * FROM portal_session WHERE username = 'owner' AND id = login LIMIT 1")[0]
    with OWNER:     # the Portal on the machine itself: every other program on localhost receives this cookie from the browser
        copied = here(pipe)("/portal/device", "", Origin=f"http://localhost:{pipe.local}",
                            Host=f"localhost:{pipe.local}")[1].get("set-cookie", "").partition(";")[0]
    pipe.store.run("INSERT INTO portal_session (id, login, host, username, password, expires) VALUES (:id, :id, '', 'owner', :p, 9e9)",
                   {"id": auth._hash(copied.partition("=")[2]), "p": row["password"]})
    got = [pipe.ask(pipe.tailnet, "/v1", Cookie=cookie)[0] for cookie in (copied, session)]
    check("the machine's own cookie and a row in the database sign nobody in from another machine", got == [401, 200], got)

    pipe.store.run("INSERT INTO account (name, kind, enabled, uid, password_hash, meta) VALUES"
                   " ('anna.b', 'user', 1, 1007, 'x', '{\"services\": [\"portal\"]}')")
    anna = Phone(pipe, "100.64.4.4")
    with mock.patch("mios_callers.LocalCallers.caller", staticmethod(lambda _scope: ((1007, 0), True))):
        allow(here(pipe), anna)
    check("a person with a dot in the name gets in", anna.look()[1] != "")


def number_is_no_code(pipe):
    phone = Phone(pipe, "100.64.5.1")
    pipe.ask(pipe.tailnet, "/portal/token", "POST", urlencode({"code": phone.number}))
    got = phone.look()[0]
    check("nobody on the tailnet can take a number away by trying them all", got == 200, got)


def containers(pipe):
    """A service behind the Portal sees the owner's requests. It must not get anything it could sign in with."""
    seen = []

    class Service(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            seen.append({k.lower(): v for k, v in self.headers.items()})
            self.send_response(200)
            self.end_headers()

        def log_message(self, *_args):
            pass
    service = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Service)
    threading.Thread(target=service.serve_forever, daemon=True).start()
    port = service.server_address[1]
    with OWNER:
        phone = Phone(pipe, "100.64.5.2")
        allow(here(pipe), phone)
    session = phone.look()[1]
    token = session.partition("=")[2]
    with mock.patch.object(portal, "_PORTAL_SERVICES", [{"port": port, "local": f"http://127.0.0.1:{port}/"}]):
        got = [pipe.ask(pipe.tailnet, f"/portal/proxy/{port}/", **HERE, **headers)[0] for headers in (
            {"Cookie": f"{session}; {phone.cookie}; theirs=1"}, {"Authorization": f"Bearer {token}"},
            {"Cookie": session, "Authorization": "Bearer theirs"})]
    link = {"Sec_Fetch_Site": "same-site", "Sec_Fetch_Mode": "navigate", "Accept": "text/html"}
    with mock.patch.object(portal, "_PORTAL_SERVICES", [{"port": port, "local": f"http://127.0.0.1:{port}/"}]):
        sent = [pipe.ask(at, path, Cookie=session, **via, **headers)[0] for at, via in ((pipe.tailnet, HERE), (pipe.local, {}))
                for path, headers in ((f"/portal/proxy/{port}/", link), ("/portal/search?q=x", link), ("/v1", link))]
    service.shutdown()
    check("a service's page on its own port cannot send the browser to its page inside the Portal",
          sent == [401, 401, 200, 403, 403, 200], sent)
    check("a service behind the Portal gets its own cookies and tokens and none of the Portal's",
          got == [200] * 3 and [(s.get("cookie"), s.get("authorization")) for s in seen] == [("theirs=1", None), (None, None), (None, "Bearer theirs")],
          (got, seen))


def copied_cookie(pipe, shared):
    """Guacamole and the editor are under the Portal's name on other ports, so the browser gives them the Portal's cookies."""
    address, theirs, root = "100.64.6.1", "100.64.6.2", mock.patch("mios_callers.owner", lambda *_: (0, 0))
    addresses = [address, "fd7a:115c:a1e0::61"]

    async def known(asked):
        return ("the owner's phone", addresses) if asked in addresses else ("another machine", [asked])
    label = f"(shared login: {shared})"
    with mock.patch.object(auth, "device", known):
        with root:
            phone = Phone(pipe, address)
            with OWNER:
                allow(here(pipe), phone)
            early = Phone(pipe, theirs)
            early.cookie = phone.cookie
            check(f"another machine cannot use the cookie of a device that waits {label}", early.look() == (403, ""))
            session = phone.look()[1]

        def opened(of, cookie=session):
            return pipe.ask(pipe.tailnet, "/v1", Cookie=cookie, X_Forwarded_For=of, **HERE)[0]
        with root:
            got = [opened(of) for of in (*addresses, theirs)]
            check(f"a copied session works on no other machine {label}", got == [200, 200, 401], got)
            password = pipe.sign_in("planted login", "owner", X_Forwarded_For=address, **HERE) if not shared else session
            got = [opened(of, password) for of in (address, theirs)]
            check(f"nor does one that was made with a password {label}", got == [200, 401], got)
        with mock.patch("mios_callers.owner", lambda *_: (810, 0)):
            check(f"a container of this machine cannot pass for the phone with it {label}", opened(address) == 401)
        with mock.patch("mios_callers.owner", lambda *_: None):
            check(f"the phone stays signed in when the kernel gives no answer {label}", opened(address) == 200)


def another_page(pipe):
    """A page on another machine of the tailnet, open in the owner's browser, which sends the Portal's cookie along."""
    with OWNER:
        phone = Phone(pipe, "100.64.5.3")
        allow(here(pipe), phone)
    session, other = phone.look()[1], "https://other.tail0000.ts.net"
    for what, headers in (("a request", {"Origin": other}), ("a picture", {"Sec_Fetch_Site": "same-site", "Sec_Fetch_Mode": "no-cors"})):
        got = pipe.ask(pipe.tailnet, "/v1", Cookie=session, Accept="text/html", **HERE, **headers)
        check(f"{what} from a page on another machine gets nothing, and signs nobody out", (got[0], got[1].get("set-cookie")) == (401, None), got)
    got = pipe.ask(pipe.tailnet, "/v1", Cookie=f"{session}; mios_portal=theirs", **HERE)[0], pipe.ask(
        pipe.tailnet, "/v1", Cookie=session.removeprefix("__Host-"), **HERE)[0]
    check("a cookie that another machine gave the browser neither counts nor signs the owner out", got == (200, 401), got)


def another_machine(pipe, shared):
    """To a browser the whole tailnet is one site: a page on another machine can give it a cookie for all of them."""
    cookie = Phone(pipe, "100.64.4.5").page[1].get("set-cookie", "")
    check(f"another machine cannot put its own number on the owner's phone (shared login: {shared})",
          cookie.startswith("__Host-") and "; Path=/;" in f"{cookie};" and "; Secure" in cookie and "domain" not in cookie.lower(), cookie)
    with mock.patch("mios_callers.counted_as", lambda _scope, _client: "uid 1005"):     # it wrote X-Forwarded-For itself
        local = Phone(pipe, "100.64.4.6")
    with OWNER:
        page = here(pipe)("/portal/devices", urlencode({"number": local.number}))[2]
    check(f"a program on this machine cannot pass for the owner's phone (shared login: {shared})",
          b"100.64.4.6" not in page and b"uid 1005" in page, page)


def locked_out(pipe):
    """PostgreSQL is down, or says that the owner is nobody: the machine itself still opens for them."""
    account = mock.Mock(pw_name="owner", pw_gid=1000)
    for what, answer in (("PostgreSQL does not answer", None), ("a program wrote that the owner is no administrator", False)):
        with mock.patch.object(mios_callers, "OWN_UID", -1), mock.patch.object(mios_callers, "owner", lambda *_: (1000, 0)), \
                mock.patch.object(mios_callers, "_administrator", lambda _uid: answer), \
                mock.patch.object(mios_callers.pwd, "getpwuid", lambda _uid: account), \
                mock.patch.object(mios_callers.os, "getgrouplist", lambda *_: [10]), \
                mock.patch.object(mios_callers.grp, "getgrnam", lambda _name: mock.Mock(gr_gid=10)):
            pipe.store.down = True
            local = {"Host": f"localhost:{pipe.local}"}
            got = here(pipe)("/portal/device", "", Origin=f"http://localhost:{pipe.local}", **local)
            cookie = got[1].get("set-cookie", "").partition(";")[0]
            opened = here(pipe)("/portal/home/desktops", None, Cookie=cookie, **local)[0]
            pipe.store.down = False
        check(f"the owner gets in on the machine itself while {what}", got[0] == 303 and opened not in (401, 403, 503), (got, opened))

    real = time.time
    with mock.patch.object(auth.time, "time", lambda: real() + 86400 * 365):        # an empty clock battery
        while not auth._too_many_attempts("100.64.4.9"):
            pass
    auth._ATTEMPTS.pop("100.64.4.10", None)
    later = time.monotonic() + auth.ATTEMPTS_S + 1
    with mock.patch.object(auth.time, "monotonic", lambda: later):
        check("a clock that was wrong does not block a device for longer than 15 minutes", not auth._too_many_attempts("100.64.4.9"))


def key_file():
    with tempfile.TemporaryDirectory() as folder, mock.patch.object(mios_credentials, "SESSION_KEY", os.path.join(folder, "key")):
        os.close(os.open(mios_credentials.SESSION_KEY, os.O_CREAT, 0o600))      # the power went out while it was written
        first = mios_credentials.session_key("mios")
        check("an unfinished key file is written again, so the devices stay signed in after a restart",
              len(first) == 32 and first == mios_credentials.session_key("mios")
              and os.stat(mios_credentials.SESSION_KEY).st_mode & 0o777 == 0o600 and os.listdir(folder) == ["key"], os.listdir(folder))


def stolen_phone():
    paths = ["/portal/home.json", "/portal/config", "/v1/models", "/portal/icon.svg"]
    ran = subprocess.run(["node", "-e", portal_tests._SW_NODE], input=json.dumps({"js": portal._PORTAL_SW, "paths": paths}),
                         capture_output=True, text=True, timeout=30)
    kept = json.loads(ran.stdout or "{}").get("put")
    check("a lost phone keeps no copy of what the Portal showed", kept == ["/portal/icon.svg"], (kept, ran.stderr[-300:]))


if __name__ == "__main__":
    key_file()
    stolen_phone()
    with portal_tests._LiveAgentPipe() as live:
        website(live)
        database(live)
        number_is_no_code(live)
        containers(live)
        another_page(live)
        copied_cookie(live, False)
        another_machine(live, False)
        locked_out(live)
    with portal_tests._LiveAgentPipe(True) as live:
        another_machine(live, True)
        copied_cookie(live, True)
    sys.exit(bool(portal_tests._fails))
