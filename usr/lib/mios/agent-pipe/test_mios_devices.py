#!/usr/bin/env python3
# AI-hint: Signing a device in to the Portal without a password, through the real server with the sign-in's tables on SQLite: who gets in, who may allow it, and how a lost device is locked.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/devices.py, usr/lib/mios/agent-pipe/test_mios_portal.py
import asyncio
import hashlib
import json
import os
import re
import sys
import tempfile
import time
from types import SimpleNamespace
from unittest import mock
from urllib.parse import urlencode

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import test_mios_portal as portal_tests  # noqa: E402
import mios_credentials  # noqa: E402
from mios_pipe import auth, devices  # noqa: E402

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
    from mios_pipe.routing import portal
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
    check("an address is only asked about when it is one", got == ((("100.64.0.9", []), 1), (("--socket=/tmp/x", []), 0)), got)


def published_key():
    """Everyone can compute a key made from the published password, so such a machine has its own."""
    from mios_pipe.routing import portal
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


if __name__ == "__main__":
    device_names()
    published_key()
    run(False)
    run(True)
    sys.exit(bool(portal_tests._fails))
