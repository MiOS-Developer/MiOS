#!/usr/bin/env python3
# AI-hint: Signing a device in to the Portal without a password, through the real server with the sign-in's tables on SQLite: who gets in, who may allow it, how a lost device is locked, and attacks on all of it by websites, programs, containers and other machines.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/devices.py, usr/lib/mios/agent-pipe/test_mios_portal.py
import asyncio
import base64
import hashlib
import http.server
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time
from types import SimpleNamespace
from unittest import mock
from urllib.parse import urlencode

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import test_mios_portal as portal_tests  # noqa: E402
import mios_callers  # noqa: E402
import mios_credentials  # noqa: E402
from mios_pipe import approvals, auth, devices  # noqa: E402
from mios_pipe.routing import portal  # noqa: E402

check = portal_tests.check
HERE = {"Host": "portal.tail0000.ts.net", "X_Forwarded_Proto": "https"}


class Phone:
    """A browser on the tailnet that asks to be let in."""

    def __init__(self, pipe, address="100.64.3.1"):
        self.pipe, self.via = pipe, {**HERE, "X_Forwarded_For": address, "Accept": "text/html"}
        self.page = pipe.ask(pipe.tailnet, "/portal/device", "POST", "", Origin=pipe.PORTAL, **self.via)
        self.cookie = self.page[1].get("set-cookie", "").partition(";")[0]
        self.number = self.cookie.partition("=")[2].partition(".")[0]

    def look(self, cookie=""):
        """(status, the Portal's session or "") when the page looks again."""
        got = self.pipe.ask(self.pipe.tailnet, "/portal/device", Cookie=cookie or self.cookie, **self.via)
        return got[0], next((c for c in re.findall(r"(?:__Host-)?mios_portal=[^;]+", got[1].get("set-cookie", ""))), "")


def allow(ask, phone, **headers):
    """Enter the phone's number and press the button: what the second page says."""
    page = ask("/portal/devices", urlencode({"number": phone.number}), **headers)
    button = re.search(rb'name="allow" value="(\w+)"', page[2])
    return ask("/portal/devices", urlencode({"number": phone.number, "allow": button[1].decode()}), **headers)[2] if button else page[2]


def run(shared):
    label = f"(shared login: {shared})"
    ttl = portal_tests._VENDOR["portal"]["device_ttl"]
    with portal_tests._LiveAgentPipe(shared) as pipe, mock.patch.dict(portal._PORTAL_TOML, {"portal": {"device_ttl": ttl}}):
        def opened(session):
            return pipe.ask(pipe.tailnet, "/v1", Cookie=session)[0] == 200

        def remote(session):
            return lambda path, body, **headers: pipe.ask(pipe.tailnet, path, "POST" if body is not None else "GET", body,
                                                          Cookie=session, **{**HERE, "Origin": pipe.PORTAL, **headers})

        def here(path, body, **headers):
            return pipe.ask(pipe.local, path, "POST" if body is not None else "GET", body, **headers)

        def local(uid, allowed=True):       # the kernel's answer about who owns the connection
            return mock.patch("mios_callers.LocalCallers.caller", staticmethod(lambda _scope: ((uid, 0), allowed)))
        # As installed: the owner has the published password, and no other one.
        pipe.store.run("UPDATE account SET password_hash = :h", {"h": mios_credentials._sha512_crypt("mios")})
        check(f"the published password signs nobody in from another machine {label}", pipe.sign_in("mios", "owner") == "")
        got = [b'formaction="/portal/device"' in pipe.ask(port, "/login")[2] for port in (pipe.tailnet, pipe.local)]
        check(f"the login page offers to sign in without a password {label}", got == [True, True], got)
        for uid, want in ((1000, (200, 401)), (850, (401, 401))):
            pipe.store.down = True      # the machine's own person gets in without the database, too
            with local(uid):
                got = here("/portal/device", "", Origin=f"http://localhost:{pipe.local}", Host=f"localhost:{pipe.local}")[1].get("set-cookie", "")
            pipe.store.down = False
            got = [pipe.ask(port, path, Cookie=got.partition(";")[0])[0] for port, path in ((pipe.local, "/portal/home/desktops"), (pipe.tailnet, "/v1"))]
            got = (200 if got[0] != 401 else 401, got[1])
            check(f"the machine itself lets {'its person' if uid == 1000 else 'nobody else'} in without any password, and only there {label}", got == want, got)

        phone, other = Phone(pipe), Phone(pipe, "100.64.3.2")
        check(f"a number lets nobody in by itself {label}", phone.look() == (200, "") and len(phone.number) == 6, phone.look())
        dropped = pipe.ask(pipe.tailnet, "/login", **phone.via)
        reopened = pipe.ask(pipe.tailnet, "/login", Cookie=phone.cookie, **phone.via)
        repeated = pipe.ask(pipe.tailnet, "/portal/device", "POST", "", Cookie=phone.cookie,
                            Origin=pipe.PORTAL, **phone.via)
        shown_again = pipe.ask(pipe.tailnet, "/portal/device", Cookie=phone.cookie, **phone.via)
        number_label = f"{phone.number[:3]} {phone.number[3:]}".encode()
        check(f"reopening sign-in with the original cookie offers resume without exposing the number {label}",
              b"Resume device sign-in" in reopened[2] and b"Resume device sign-in" not in dropped[2]
              and number_label not in reopened[2])
        check(f"repeated passwordless sign-in resumes the same device number without changing its cookie {label}",
              repeated[0] == 303 and repeated[1].get("location") == "/portal/device"
              and not repeated[1].get("set-cookie") and number_label in shown_again[2])
        with local(1000):
            got = allow(here, phone)
        check(f"the machine itself lets its person allow a device without any password {label}", b"is signed in" in got, got)
        got = other.look(f"__Host-{devices.COOKIE}={phone.number}.{other.cookie.partition('.')[2]}")
        check(f"only the browser that showed the number gets in {label}", got == (403, ""), got)
        status, session = phone.look()
        check(f"the phone is signed in as the owner {label}", status == 303 and opened(session), (status, session))
        check(f"a number works once {label}", phone.look() == (403, ""))
        row = pipe.store.run("SELECT username, expires FROM portal_session WHERE id = :id", {"id": auth._hash(session.partition("=")[2])})[0]
        got = row["username"], round((row["expires"] - time.time()) / 86400)
        check(f"it stays signed in for [portal].device_ttl {label}", got == ("owner", ttl // 86400), got)
        if not shared:
            with mock.patch("time.time", lambda now=time.time() + 80 * 86400: now):
                check("its signature lasts as long", portal._portal_token_ok(session.partition("=")[2]))
        token = portal_tests.mcp_token(pipe, session, "/mcp")[1]
        row = pipe.store.run("SELECT expires FROM portal_session WHERE id = :id", {"id": auth._hash(token)})[0]
        got = round((row["expires"] - time.time()) / 86400)
        check(f"a program it allows still has to ask again after [portal].session_ttl {label}", got == portal.PORTAL_SESSION_TTL // 86400, got)
        pipe.store.run("UPDATE portal_session SET expires = 1 WHERE id = :id", {"id": auth._hash(token)})
        got = pipe.ask(pipe.local, f"/portal/session?host={pipe.AI}/mcp", Authorization=f"Bearer {token}")[0]
        check(f"and is refused then, while the phone stays signed in {label}", (got, opened(session)) == (401, True), got)

        got = allow(remote(session), other)
        check(f"a signed-in device lets the next one in {label}", b"is signed in" in got, got)
        laptop = other.look()[1]
        page = remote(laptop)("/portal/devices", None)[2]
        check(f"the list has both {label}", page.count(b"100.64.3.") == 2 and page.count(b"(this device)") == 1, page)
        lost = auth._hash(session.partition("=")[2])
        remote(laptop)("/portal/devices", urlencode({"end": lost}))
        check(f"a lost phone is locked from another device {label}", (opened(session), opened(laptop)) == (False, True))

        pipe.store.run("INSERT INTO portal_session VALUES ('annas', 'annas', '', 'anna', 'x', 9e9, 'a tablet')")
        page = remote(laptop)("/portal/devices", urlencode({"end": "annas"}))[2]
        got = b"a tablet" in page, len(pipe.store.run("SELECT 1 FROM portal_session WHERE id = 'annas'"))
        check(f"nobody sees or signs out another person's devices {label}", got == (False, 1), got)

        # who may allow
        waiting = Phone(pipe, "100.64.3.3")

        def refused(what, page, by=waiting):
            check(f"{what} lets no device in {label}", b"is signed in" not in page and by.look() == (200, ""), page)
        pipe.store.run("INSERT INTO account (name, kind, enabled, uid, password_hash, is_admin) VALUES ('service', 'user', 1, 850, 'x', 1),"
                       " ('root', 'user', 1, 0, 'x', 1)")       # any program can write that to this machine's database
        refused("nobody signed in", allow(remote(""), waiting))
        refused("a page of another machine on the tailnet", allow(remote(laptop), waiting, Origin="https://other.tail0000.ts.net"))
        for what, uid, allowed, headers in (
                ("a service on this machine", 850, True, {}), ("an account that may not use the tools", 1000, False, {}),
                ("root, for whoever connected to its forwarder", 0, True, {}), ("an account PostgreSQL does not know", 1234, True, {}),
                ("a website that gives its name this machine's address", 1000, True, {"Host": "evil.example", "Origin": "http://evil.example"}),
                ("another page of this machine", 1000, True, {"Origin": "http://localhost:3000"})):
            with local(uid, allowed):
                refused(what, allow(here, waiting, **headers))
        pipe.store.run("UPDATE portal_code SET login = 'owner' WHERE code_hash = :n", {"n": auth._hash(waiting.number)})
        if shared:      # only a machine's certificate opens that database, and what it says counts
            check("the shared database decides", waiting.look()[0] == 303)
        else:
            check("a program that writes to this machine's database lets no device in", waiting.look() == (403, ""))

        # the page someone confirmed is the device that gets in
        asked, forged = Phone(pipe, "100.64.3.4"), Phone(pipe, "100.64.3.5")
        remote(laptop)("/portal/devices", urlencode({"number": forged.number, "allow": auth._hash(asked.cookie.partition(".")[2])}))
        check(f"another device cannot take the place of the one that was confirmed {label}", forged.look() == (200, ""))
        with mock.patch.object(devices.time, "time", lambda now=time.time() + devices.WAIT_S + 1: now):
            got = allow(remote(laptop), asked), asked.look()[0]
        check(f"a number ends after {devices.WAIT_S // 60} minutes {label}", b"No device shows this number" in got[0] and got[1] == 403, got)

        many = [Phone(pipe, "100.64.3.6").page[0] for _ in range(6)]
        check(f"one address gets five numbers {label}", many == [303] * 5 + [429], many)
        got = [pipe.ask(pipe.tailnet, path, Cookie=laptop, Tailscale_Funnel_Request="?1")[0] for path in ("/", "/login", "/v1", "ws:/v1/events/ws")]
        check(f"nothing is published to the internet, not even with a session {label}", got == [403] * 4, got)
        pipe.store.run("UPDATE account SET enabled = 0 WHERE name = 'owner'")
        check(f"a person who is switched off is out on every device {label}", not opened(laptop))
        pipe.store.run("UPDATE account SET enabled = 1 WHERE name = 'owner'")
        pipe.store.down = True
        got = Phone(pipe, "100.64.3.7").page[0], remote(laptop)("/portal/devices", None)[0], phone.look()[0]
        pipe.store.down = False
        check(f"no answer from PostgreSQL lets nobody in {label}", got == (503, 503, 503), got)


def device_names():
    """A tagged machine belongs to no person; what Tailscale does not know stays an address."""
    def asked(says, address="100.64.0.9"):
        ran = []

        async def program(*argv, **_kw):
            ran.append(argv)

            async def communicate():
                return json.dumps(says).encode(), b""
            return SimpleNamespace(communicate=communicate, returncode=0)
        with mock.patch.object(auth.asyncio, "create_subprocess_exec", program):
            return asyncio.run(auth.device(address)), len(ran)
    node = {"ComputedName": "phone", "Hostinfo": {"OS": "iOS"}, "Addresses": ["100.64.0.9/32", "fd7a:115c:a1e0::9/128"]}
    addresses = ["100.64.0.9", "fd7a:115c:a1e0::9"]
    got = asked({"Node": node, "UserProfile": {"LoginName": "anna@example.com"}})
    check("the page names the device and whose it is", got == (("phone (iOS), anna@example.com", addresses), 1), got)
    got = asked({"Node": {**node, "Tags": ["tag:mios"]}, "UserProfile": {"LoginName": "tagged-devices"}})
    check("a tagged machine belongs to nobody", got == (("phone (iOS)", addresses), 1), got)
    got = asked("no match"), asked({}, "--socket=/tmp/x")
    check("an address is only asked about when it is one, and a tailnet address holds the login without Tailscale's answer",
          got == ((("100.64.0.9", ["100.64.0.9"]), 1), (("--socket=/tmp/x", []), 0)), got)
    got = asked("no match", "fd7a:115c:a1e0:0::9"), asked("no match", "192.168.1.9")
    check("so does its IPv6 one, and no address from elsewhere",
          got == ((("fd7a:115c:a1e0:0::9", ["fd7a:115c:a1e0::9"]), 1), (("192.168.1.9", []), 1)), got)


def published_key():
    """Everyone can compute a key made from the published password, so such a machine has its own."""
    with tempfile.TemporaryDirectory() as folder:
        path = os.path.join(folder, "key")

        def key(password):
            with mock.patch.object(portal, "PORTAL_PASSWORD", password), mock.patch.object(portal, "_portal_secret_cfg", ""), \
                 mock.patch.object(mios_credentials, "SESSION_KEY", path):
                return portal._portal_session_key()
        first, again, own = key("mios"), key("mios"), key("a password of the owner")
        public = hashlib.pbkdf2_hmac("sha256", b"mios", b"mios-portal-session|v2", 600000)
        check("the published password makes no session key", first != public and len(first) == 32)
        check("that key stays the same after a restart, and only this service reads it",
              again == first and os.stat(path).st_mode & 0o777 == 0o600)
        check("an own password makes the key as before", own != first and own == hashlib.pbkdf2_hmac(
            "sha256", b"a password of the owner", b"mios-portal-session|v2", 600000))


# Attacks: who tries to get in, or to keep the owner out.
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
    seen, own = [], {"X-Theirs": "1", "Service-Worker-Allowed": "/", "Clear-Site-Data": '"cookies"'}

    class Service(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            seen.append({k.lower(): v for k, v in self.headers.items()})
            self.send_response(200)
            for name in own:
                self.send_header(name, own[name])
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
    with mock.patch.object(portal, "_PORTAL_SERVICES", [{"port": port, "local": f"http://127.0.0.1:{port}/"}]):
        answer = {k.lower() for k in pipe.ask(pipe.tailnet, f"/portal/proxy/{port}/", Cookie=session, **HERE)[1]}
    check("a service behind the Portal can neither take it over for good nor sign the person out",
          answer & {name.lower() for name in own} == {"x-theirs"}, answer)
    seen.pop()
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


    with mock.patch.object(auth.socket, "gethostname", lambda: "New-Name"):
        got = [pipe.ask(pipe.local, "/v1", Host=f"{name}:{pipe.local}")[0] for name in ("new-name", "localhost")]
    check("a machine with a new name still opens for its owner", got == [200, 200], got)


def home_network():
    """A machine whose port is open to the home network, as before this release."""
    served, sent = [], []

    async def app(scope, _receive, _send):
        served.append(scope["path"])

    async def send(message):
        sent.append(message.get("status"))
    gate = auth.TailnetSignIn(mios_callers.LocalCallers(app, {"/portal/session"}), local_port=8700, tailnet=["100.64.0.0/10"])
    paths = ("/", "/v1", "/login", "/portal/login", "/portal/device", "/portal/devices", "/portal/config")
    for path in paths:
        for headers in ([], [(b"host", b"localhost:8700"), (b"x-forwarded-for", b"127.0.0.1")]):
            asyncio.run(gate({"type": "http", "method": "POST", "path": path, "scheme": "http", "query_string": b"", "headers": headers,
                              "server": ("192.168.1.2", 8700), "client": ("192.168.1.9", 40000)}, None, send))
    got = {status for status in sent if status}
    check("nobody on the home network gets anything, not even the login page", (served, got) == ([], {401}), (served, sent))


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


def same_tab_links():
    from types import SimpleNamespace
    def request(host, scheme="https", tailnet=True, query=None):
        return SimpleNamespace(scope={"scheme": scheme, "mios_tailnet": tailnet},
                               headers={"host": host}, query_params=query or {})
    host = "tail0000.ts.net"
    with mock.patch.dict(os.environ, {"MIOS_DEVICE_APPROVAL_TAILNET": host, "MIOS_DEVICE_APPROVAL_NODE": ""}), mock.patch.object(devices.shared_login, "enabled", return_value=True):
        out = devices._same_tab_url(request(f"open-webui.{host}"))
        back = devices._same_tab_url(request(f"portal.{host}", query={"from": "open-webui", "next": "https://outside.invalid"}),
                                     back=True)
        check("same-tab approval uses only explicitly configured HTTPS destinations",
              (out, back) == (f"https://portal.{host}/portal/devices?from=open-webui",
                              f"https://open-webui.{host}/portal/device"))
        for req in (request("example.invalid"), request(f"open-webui.{host}", scheme="http"),
                    request(f"open-webui.{host}", tailnet=False)):
            check("same-tab link rejects unconfigured hosts and non-tailnet requests", devices._same_tab_url(req) == "")
        check("return link is not shown without the fixed service marker",
              not devices._same_tab_url(request(f"portal.{host}"), back=True))
    with mock.patch.object(devices.shared_login, "enabled", return_value=False):
        with mock.patch.dict(os.environ, {"MIOS_DEVICE_APPROVAL_TAILNET": host, "MIOS_DEVICE_APPROVAL_NODE": ""}):
            check("local approval store does not link to a load-balanced Portal",
                  not devices._same_tab_url(request(f"open-webui.{host}")))
        with mock.patch.dict(os.environ, {"MIOS_DEVICE_APPROVAL_TAILNET": host, "MIOS_DEVICE_APPROVAL_NODE": "mios-b550"}):
            check("local approval links to the explicitly configured issuing node",
                  devices._same_tab_url(request(f"open-webui.{host}")) ==
                  f"https://mios-b550.{host}/portal/devices?from=open-webui")
            check("the pinned node can return to Open WebUI; the shared Portal cannot",
                  devices._same_tab_url(request(f"mios-b550.{host}", query={"from": "open-webui"}), back=True) ==
                  f"https://open-webui.{host}/portal/device" and not
                  devices._same_tab_url(request(f"portal.{host}", query={"from": "open-webui"}), back=True))
        for bad in ("portal", "open-webui", "mios-b550.attacker.invalid", "node:123"):
            with mock.patch.dict(os.environ, {"MIOS_DEVICE_APPROVAL_TAILNET": host, "MIOS_DEVICE_APPROVAL_NODE": bad}):
                check("invalid node configuration fails closed",
                      not devices._same_tab_url(request(f"open-webui.{host}")))
    with mock.patch.dict(os.environ, {"MIOS_DEVICE_APPROVAL_TAILNET": "outside.invalid/?token=bad"}):
        check("malformed deployment config fails closed", not devices._same_tab_url(request("open-webui.outside.invalid")))


def second_step(shared):
    """The Portal's second step over https, as a browser goes through it, and the page that sets up the code app."""
    label, secret, phone, other = f"(shared login: {shared})", approvals._new_secret(), "100.64.7.1", "100.64.7.2"
    settings = {**portal_tests._VENDOR["security"]["sign_in"], "mode": "on", "services": ["portal"], "methods": ["totp", "approval"]}

    async def device(address):
        return f"device {address}", [address]

    def code(key, periods=0):
        return approvals.code_at(key, int(time.time() // settings["totp"]["period_s"]) + periods)

    def shown(page):        # the secret and the page's own value, when it shows them
        found = re.search(rb"([A-Z2-7]{4}(?: [A-Z2-7]{4}){7,})</code>", page), re.search(rb'name="setup" value="([^"]+)"', page)
        return tuple(f[1].decode().replace(" ", "") if f else "" for f in found)
    with tempfile.TemporaryDirectory() as store, mock.patch.object(approvals, "sign_in_settings", lambda: settings), \
            mock.patch.object(approvals, "_store_dir", lambda: store), mock.patch.object(auth, "device", device), \
            portal_tests._LiveAgentPipe(shared) as pipe:
        if shared:
            pipe.store.run("CREATE TABLE IF NOT EXISTS second_factor (name text PRIMARY KEY, secret text, since real)")
            pipe.store.run("UPDATE account SET password_hash = :h", {"h": mios_credentials._sha512_crypt("planted login")})
        approvals._write_store("owner", {"secret": secret, "since": 0, "last": -1})

        def ask(path, body=None, cookie="", address=phone):
            return pipe.ask(pipe.tailnet, path, "GET" if body is None else "POST", None if body is None else urlencode(body),
                            Cookie=cookie, X_Forwarded_For=address, Origin=pipe.PORTAL, Accept="text/html", **HERE)

        def password():
            got = ask("/portal/login", {"username": "owner", "password": "planted login"})
            return got[0], got[1].get("location"), got[1].get("set-cookie", "")
        status, place, cookie = password()
        check(f"a browser keeps the cookie of the second step {label}", (status, place) == (303, "/portal/second-step")
              and cookie.startswith("__Host-") and "; Path=/;" in f"{cookie};" and "; Secure" in cookie, (status, place, cookie))
        step = cookie.partition(";")[0]
        got = ask("/portal/second-step", {"code": code(secret, -1)}, step)
        session = got[1].get("set-cookie", "").partition(";")[0]
        check(f"the right code signs in {label}", got[0] == 303 and "mios_portal=" in session, got)
        got = [ask("/v1", cookie=session, address=a)[0] for a in (phone, other)]
        check(f"that login opens on its own device and no other {label}", got == [200, 303], got)

        begun = password()[2].partition(";")[0]
        kept = pipe.store.run("SELECT password_hash FROM account WHERE name = 'owner'")[0]["password_hash"]
        pipe.store.run("UPDATE account SET password_hash = :h WHERE name = 'owner'", {"h": mios_credentials._sha512_crypt("a new one")})
        approvals._write_store("owner", {"secret": secret, "since": 0, "last": -1})
        got = ask("/portal/second-step", {"code": code(secret)}, begun)
        check(f"a second step begun before a password change signs nobody in {label}",
              got[0] == 403 and "mios_portal=" not in got[1].get("set-cookie", ""), got)
        pipe.store.run("UPDATE account SET password_hash = :h WHERE name = 'owner'", {"h": kept})
        approvals._write_store("owner", {"secret": secret, "since": 0, "last": -1})

        rid = "one yes"
        pipe.store.run("INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES"
                       " (:i, '', '{}', 'approval', '42', 'allow:here', :e)", {"i": auth._hash(rid), "e": time.time() + 60})
        read, both = approvals._db, threading.Barrier(2)

        async def slow(sql, params=None):       # both have read the yes before either takes it
            rows = await read(sql, params)
            if sql.startswith("SELECT login, expires"):
                await asyncio.to_thread(both.wait, 10)
            return rows

        async def two():
            return sorted(await asyncio.gather(approvals.answer_of(rid), approvals.answer_of(rid)))
        with mock.patch.object(approvals, "_db", slow):
            got = asyncio.run(two())
        check(f"one yes lets one sign-in in {label}", got == ["allow", "deny"], got)

        page = ask("/portal/second-factor", {"do": "new", "current": code(secret)}, session)[2]
        new, setup = shown(page)
        check(f"a new code app is shown to the page that asked for it {label}", len(new) >= 32 and bool(setup), page)
        got = ask("/portal/second-factor", cookie=session)[2], ask("/portal/second-factor", {"code": code(new)}, session)[2]
        check(f"the person's other pages neither see its secret nor finish it {label}",
              not any(new.encode() in page.replace(b" ", b"") for page in got) and approvals._read_store("owner")["secret"] == secret, got)
        ask("/portal/second-factor", {"code": code(new), "setup": setup}, session)
        check(f"the page that has it sets it up {label}", approvals._read_store("owner")["secret"] == new)
        if not shared:
            return
        newer = approvals._new_secret()

        async def setup_meanwhile():        # another code app is saved after the copy read the old one
            saving = []

            async def save():
                async with approvals._SECRET_LOCK:
                    await approvals.save_shared_code("owner", newer, time.time())
                    approvals._write_store("owner", {"secret": newer, "since": time.time(), "last": 7})

            async def slow(sql, params=None):
                rows = await read(sql, params)
                if sql.startswith("SELECT name, secret"):
                    saving.append(asyncio.create_task(save()))
                    await asyncio.sleep(0.5)
                return rows
            with mock.patch.object(approvals, "_db", slow):
                await approvals.sync_codes()
                await saving[0]
        asyncio.run(setup_meanwhile())
        got = approvals._read_store("owner")
        check(f"a copy never brings an old code app back, nor forgets a used code {label}",
              (got["secret"], got["last"]) == (newer, 7), got)


if __name__ == "__main__":
    device_names()
    # The rest asks from any address with any login: no address there is one of the tailnet's.
    mock.patch.object(auth, "_TAILNET", ((), ())).start()
    second_step(False)
    second_step(True)
    same_tab_links()
    published_key()
    run(False)
    run(True)
    home_network()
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
