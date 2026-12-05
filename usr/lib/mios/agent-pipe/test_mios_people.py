#!/usr/bin/env python3
# AI-hint: The sign-in through the container mios-home, as a second process with the database: the Portal never asks the database itself, gets no password hash, and cannot say who someone is.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/people.py, usr/libexec/mios/mios-home, usr/lib/mios/agent-pipe/test_mios_devices.py
import asyncio
import inspect
import os
import subprocess
import sys
import tempfile
import time
from unittest import mock
from urllib.parse import urlencode

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import test_mios_devices as device_tests  # noqa: E402
import test_mios_portal as portal_tests  # noqa: E402
from mios_pipe import auth, people, shared_login  # noqa: E402

check = portal_tests.check
# mios-home serve, with the tests' tables instead of PostgreSQL
SERVE = f"""
import asyncio, sys
sys.path.insert(0, {HERE!r})
from test_mios_portal import _Store
from mios_pipe import people, shared_login
path, socket, portal = sys.argv[1:]
store = _Store.__new__(_Store)
store.path, store.down, store.hangs, store.asked = path, False, 0, []
shared_login.SERVERS[:] = ["one"]
shared_login.ask = store.answer
asyncio.run(people.serve(socket, int(portal)))
"""


class Home:
    """The container: `portal` is the account it takes for the Portal's."""

    def __init__(self, database, portal=os.getuid()):
        self.folder = tempfile.TemporaryDirectory()
        self.socket = self.folder.name + "/people"
        self.process = subprocess.Popen([sys.executable, "-c", SERVE, database, self.socket, str(portal)], stderr=subprocess.PIPE)

    def __enter__(self):
        end = time.time() + 30
        while not os.path.exists(self.socket) and time.time() < end and self.process.poll() is None:
            time.sleep(0.05)
        time.sleep(0.1)
        self.patch = mock.patch.object(people, "SOCKET", self.socket)
        self.patch.start()
        return self

    def __exit__(self, *_exc):
        self.patch.stop()
        self.process.kill()
        self.process.wait()
        self.process.stderr.close()
        self.folder.cleanup()


def main():
    with portal_tests._LiveAgentPipe(shared=True) as pipe:
        session, secret = portal_tests.own_login(pipe), pipe.store.run("SELECT password_hash FROM account WHERE name = 'owner'")[0]["password_hash"]
        login = auth._hash(session.partition("=")[2])

        async def never(sql, _params=None):
            asked.append(sql)
            return None
        asked = []
        with Home(pipe.store.path) as home, mock.patch.object(shared_login, "ask", never):
            def opened(cookie):
                return pipe.ask(pipe.tailnet, "/v1", Cookie=cookie)[0]
            check("a person who is signed in stays signed in", opened(session) == 200)
            got = [bool(pipe.sign_in(pw, "owner", X_Forwarded_For=f"100.64.9.{i}")) for i, pw in enumerate(("owner's own", "wrong", "mios"))]
            check("they sign in with their own password", got == [True, False, False], got)
            status, token = portal_tests.mcp_token(pipe, session, "/mcp")
            got = status, *(pipe.ask(pipe.local, f"/portal/session?host={pipe.AI}{path}", Authorization=f"Bearer {token}")[0] for path in ("/mcp", "/mcp/computer"))
            check("a program gets a token for one service", got == (200, 200, 401), got)
            phone = device_tests.Phone(pipe)

            def signed_in(path, body, **headers):
                return pipe.ask(pipe.tailnet, path, "POST", body, Cookie=session, **device_tests.HERE, Origin=pipe.PORTAL, **headers)
            got = device_tests.allow(signed_in, phone), phone.look()
            check("a signed-in device lets another one in", b"is signed in" in got[0] and opened(got[1][1]) == 200, got)
            waiting = device_tests.Phone(pipe, "100.64.3.2")
            with mock.patch("mios_callers.LocalCallers.caller", staticmethod(lambda _scope: ((1000, 0), True))):
                page = pipe.ask(pipe.local, "/portal/devices", "POST", urlencode({"number": waiting.number}))[2]
            check("on the machine itself the page names the command instead", b"mios-home" in page, page)
            check("the Portal never asks the database itself", asked == [], asked)

            # what the Portal's account can get there
            number, device = auth._hash(waiting.number), auth._hash(waiting.cookie.partition(".")[2])
            values = {"session": {"token": login}, "log_in": dict(token="t", user="owner", password="x", device="", ttl=1),
                      "password": dict(user="owner", password="x"), "administrator": {"account": 1000},
                      "add_program": dict(program="p", callbacks=[]), "callbacks": {"program": "p"}, "log_out": {"token": "none"},
                      "allow_program": dict(login=login, code="c", program="p", callback="", service="", proof=""),
                      "program_token": dict(token="x", code="c", program="", callback="", service="", proof="", ttl=1),
                      "add_device": dict(number="n", secret="s", device=""), "let_in": dict(number=number, secret=device, token="t", ttl=1),
                      "devices": dict(login=login, number=number)}
            answers = {name: asyncio.run(people.ask(name, **v)) for name, v in values.items()}
            check("every question is answered", set(values) == set(people.QUESTIONS) and None not in answers.values(), answers)
            check("no answer has a password hash", secret not in str(answers) and auth._hash(secret) not in str(answers), answers)
            check("no question takes a person's name without their password",
                  [n for n, f in people.QUESTIONS.items() if {"user", "username"} & set(inspect.signature(f).parameters)] == ["password", "log_in"]
                  and all("password" in inspect.signature(people.QUESTIONS[n]).parameters for n in ("password", "log_in")))
            check("the login after the second step, which needs no password, is no question", "log_in_after_step" not in people.QUESTIONS)
            for label, question, v in (("who is in front of the machine", "devices", dict(uid=1000, number=number, allow=device)),
                                       ("a login that does not exist", "devices", dict(login="owner", number=number, allow=device)),
                                       ("a login that does not exist, for a program", "allow_program", {**values["allow_program"], "login": "owner"})):
                got = asyncio.run(people.ask(question, **v))
                check(f"the Portal cannot make up {label}", not got and waiting.look() == (200, ""), got)
            got = [asyncio.run(people.ask(*q, **v)) for q, v in ((("_db",), {"sql": "SELECT 1"}), (("serve",), {}), (("session",), {"token": login, "x": 1}))]
            check("nothing else is answered", got == [None, None, None], got)

        # a person's own program on this machine
        # the account of whoever runs these tests; that is the owner's own when they run as the owner's login (1000)
        me = "owner" if os.getuid() == people.OWNER_UID else "me"
        if me == "me":
            pipe.store.run("INSERT INTO account (name, kind, enabled, uid, password_hash) VALUES ('me', 'user', 1, :uid, 'x')", {"uid": os.getuid()})
        with Home(pipe.store.path, portal=850):
            got = asyncio.run(people.ask("devices", number=number)) or {}
            check("a person's own program asks about that person only", (got.get("user"), (got.get("asks") or {}).get("secret")) == (me, device), got)
            got = [asyncio.run(people.ask(q, **values[q])) for q in values if q != "devices"] + [asyncio.run(people.ask("devices", login=login)),
                                                                                                asyncio.run(people.ask("devices", uid=1000))]
            check("and gets no other answer", got == [None] * len(got), got)
            got = asyncio.run(people.ask("devices", number=number, allow=device))["allowed"]
        with Home(pipe.store.path):
            status, cookie = waiting.look()
        check("it lets a device in without any password", bool(got) and status == 303 and pipe.store.run(
            "SELECT username FROM portal_session WHERE id = :id", {"id": auth._hash(cookie.partition("=")[2])})[0]["username"] == me, (got, status))
        with mock.patch.object(people, "SOCKET", home.socket), mock.patch.object(shared_login, "ask", never):
            got = pipe.ask(pipe.tailnet, "/v1", Cookie=session)[0]
        check("without the container nobody is let in, and the database is not asked instead", (got, asked) == (503, []), (got, asked))


if __name__ == "__main__":
    main()
    sys.exit(bool(portal_tests._fails))
