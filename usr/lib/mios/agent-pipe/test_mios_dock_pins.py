#!/usr/bin/env python3
# AI-hint: One person's dock pins on two machines that share a login database: order, versions, who may ask, and what an outage does. Runs on PostgreSQL where its programs are installed, with the tables of mios.toml.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/dock_pins.py, usr/share/mios/mios.toml [shared_login].additions
"""The dock's pins in the login database all machines share."""

import asyncio
import glob
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [HERE, os.path.dirname(HERE)]
from mios_pipe import dock_pins as pins, shared_login  # noqa: E402

ROOT = Path(HERE).parents[3]
LOGIN = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))["shared_login"]
BIN = next(iter(sorted(glob.glob("/usr/lib/postgresql/*/bin"), reverse=True)), os.path.dirname(shutil.which("initdb") or ""))


class Database:
    """A PostgreSQL of its own with the tables of mios.toml, asked through psql as the role of a machine."""

    def __init__(self):
        self.dir = tempfile.mkdtemp(prefix="mios-dock-pins-")
        self.as_user = []
        if os.geteuid() == 0:       # PostgreSQL refuses root
            shutil.chown(self.dir, "nobody")
            self.as_user = ["runuser", "-u", "nobody", "--"]
        self.run(f"{BIN}/initdb", "-D", f"{self.dir}/data", "-U", "postgres", "-A", "trust", "-E", "UTF8", "--locale", "C")
        self.run(f"{BIN}/pg_ctl", "-D", f"{self.dir}/data", "-w", "-l", f"{self.dir}/log", "-o",
                 f"-c listen_addresses= -c unix_socket_directories={self.dir} -c wal_level=replica", "start")
        self.sql("CREATE DATABASE login", db="postgres")
        self.sql(LOGIN["tables"])
        for _twice in range(2):     # the server in charge runs it at every start
            self.sql(LOGIN["additions"])
        self.sql("CREATE ROLE blade LOGIN IN ROLE portal; INSERT INTO account (name, uid, is_admin, password_hash) VALUES"
                 " ('owner', 1000, true, '$y$j9T$x'), ('member', 2000, false, NULL)")

    def run(self, *command, **more):
        return subprocess.run([*self.as_user, *command], check=True, capture_output=True, text=True, cwd="/", **more).stdout

    def sql(self, text, role="postgres", db="login"):
        return self.run(f"{BIN}/psql", "-h", self.dir, "-U", role, "-d", db, "-XAtq", "-v", "ON_ERROR_STOP=1", input=text)

    async def ask(self, sql, values):
        """As shared_login.ask: the rows, with the parameters quoted here instead of by psycopg."""
        def quoted(match):
            value = values[match.group(1)]
            return str(value) if isinstance(value, int) else "'" + value.replace("'", "''") + "'"
        text = re.sub(r"%\((\w+)\)s", quoted, sql)
        found = self.sql(f"WITH answer AS ({text}) SELECT row_to_json(answer) FROM answer", role="blade")
        return [json.loads(line) for line in found.splitlines()]

    def close(self):
        self.run(f"{BIN}/pg_ctl", "-D", f"{self.dir}/data", "-m", "immediate", "stop")
        shutil.rmtree(self.dir, ignore_errors=True)


@unittest.skipUnless(BIN and os.path.exists(f"{BIN}/initdb"), "PostgreSQL is not installed")
class SharedPins(unittest.IsolatedAsyncioTestCase):
    @classmethod
    def setUpClass(cls):
        cls.db = Database()

    @classmethod
    def tearDownClass(cls):
        cls.db.close()

    def setUp(self):
        self.db.sql("DELETE FROM desktop_dock_pins; UPDATE account SET enabled = true")

    async def test_the_order_is_the_same_on_every_machine_and_each_person_has_their_own(self):
        ask = self.db.ask
        self.assertEqual(await pins.get(ask, 1000, "owner"), (200, {"revision": 0, "pins": None}))
        wanted = ["org.example.Z", "Some App", "it's", "org.example.A"]
        self.assertEqual(await pins.put(ask, 1000, "owner", 0, wanted), (200, {"revision": 1, "pins": wanted}))
        self.assertEqual(await pins.get(ask, 1000, "owner"), (200, {"revision": 1, "pins": wanted}))
        self.assertEqual(await pins.put(ask, 2000, "member", 0, []), (200, {"revision": 1, "pins": []}))
        self.assertEqual(await pins.put(ask, 2000, "owner", 1, ["wrong"]), (403, None))
        self.assertEqual(await pins.get(ask, 1000, "member"), (403, None))
        self.assertEqual((await pins.get(ask, 1000, "owner"))[1]["pins"], wanted)

    async def test_an_older_version_never_replaces_a_newer_one(self):
        ask = self.db.ask
        self.assertEqual((await pins.put(ask, 1000, "owner", 0, ["first"]))[0], 200)
        self.assertEqual(await pins.put(ask, 1000, "owner", 0, ["also-first"]), (409, {"revision": 1, "pins": ["first"]}))
        self.assertEqual((await pins.put(ask, 1000, "owner", 1, ["new"]))[0], 200)
        self.assertEqual(await pins.put(ask, 1000, "owner", 1, ["stale"]), (409, {"revision": 2, "pins": ["new"]}))

    async def test_a_person_who_was_switched_off_gets_nothing(self):
        ask = self.db.ask
        await pins.put(ask, 2000, "member", 0, ["x"])
        self.db.sql("UPDATE account SET enabled = false WHERE uid = 2000")
        self.assertEqual(await pins.get(ask, 2000, "member"), (403, None))
        self.assertEqual(await pins.put(ask, 2000, "member", 1, ["y"]), (403, None))

    async def test_the_longest_list_fits_the_table(self):
        longest = [f"{n:02}" + "a" * (pins.MAX_ID - 2) for n in range(pins.MAX_PINS)]
        self.assertEqual((await pins.put(self.db.ask, 1000, "owner", 0, longest))[0], 200)

    async def test_an_outage_is_said_and_never_tried_twice(self):
        asked = []

        async def down(sql, _values):
            asked.append(sql)
        self.assertEqual(await pins.put(down, 1000, "owner", 1, ["x"]), (503, None))
        self.assertEqual(asked, [pins.UPDATE])


class Lists(unittest.TestCase):
    def test_what_is_no_pin_list(self):
        for value in ("firefox", ["../bad"], [".hidden"], ["A", "a"], ["x.desktop"], [2], [""], [" x"], ["a\nb"], ["z" * 129],
                      [str(n) for n in range(65)]):
            with self.subTest(value=value), self.assertRaises(ValueError):
                pins.pin_ids(value)


class Requests(unittest.TestCase):
    """The route, with the caller's account from the connection."""

    def setUp(self):
        from fastapi import FastAPI
        self.app = FastAPI()
        self.app.include_router(pins.router)
        self.asked = []

        async def ask(sql, values):
            self.asked.append((sql, values))
            return [{"revision": 3, "pins": '["a"]'}]
        me = mock.Mock(pw_name="owner")
        for patch in (mock.patch.object(shared_login, "SERVERS", ["one"]), mock.patch.object(shared_login, "ask", ask),
                      mock.patch.object(pins.pwd, "getpwuid", lambda _uid: me)):
            patch.start()
            self.addCleanup(patch.stop)

    def send(self, method="GET", body=b"", uid=1000, **scope):
        got = {}

        async def receive():
            return {"type": "http.request", "body": body}

        async def send(message):
            got.setdefault("status", message.get("status"))
            got["body"] = message.get("body", b"")
        asyncio.run(self.app({"type": "http", "method": method, "path": pins.PATH, "query_string": b"", "headers": [(b"x-uid", b"2000")],
                              "server": ("/run/x", None), "client": None, "peercred": (1, uid, uid), **scope}, receive, send))
        return got["status"], json.loads(got["body"])

    def test_the_account_comes_from_the_connection(self):
        self.assertEqual(self.send(), (200, {"revision": 3, "pins": ["a"]}))
        self.assertEqual(self.asked[0][1], {"uid": 1000, "name": "owner"})

    def test_a_change_is_saved_for_that_account_only(self):
        body = json.dumps({"revision": 2, "pins": ["a"], "uid": 2000, "name": "member"}).encode()
        self.assertEqual(self.send("PUT", body)[0], 200)
        self.assertEqual(self.asked[0][1], {"uid": 1000, "name": "owner", "revision": 2, "pins": '["a"]'})

    def test_who_gets_nothing(self):
        for want, scope in ((404, {"mios_tailnet": True}), (403, {"uid": 815}), (403, {"peercred": None})):
            with self.subTest(scope=scope):
                self.assertEqual(self.send(**scope)[0], want)
        with mock.patch.object(shared_login, "SERVERS", []):
            self.assertEqual(self.send()[0], 503)
        self.assertEqual(self.asked, [])

    def test_a_broken_change_reaches_no_database(self):
        for body in (b"", b"[]", b"{}", b'{"revision": -1, "pins": []}', b'{"revision": true, "pins": []}',
                     b'{"revision": 0, "pins": ["/etc"]}', b" " * (pins.MAX_BODY + 1)):
            with self.subTest(body=body[:30]):
                self.assertEqual(self.send("PUT", body)[0], 400)
        self.assertEqual(self.asked, [])


if __name__ == "__main__":
    unittest.main()
