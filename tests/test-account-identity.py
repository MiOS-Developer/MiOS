#!/usr/bin/env python3
# AI-hint: Account identity is versioned by the shared login authority; a local header or cache cannot name the person.
"""Versioned account identity for the desktop session."""

from __future__ import annotations

import asyncio
import json
import os
import sys
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path[:0] = [os.path.join(ROOT, "usr/lib/mios/agent-pipe"), os.path.join(ROOT, "usr/lib/mios")]

from mios_pipe import account_identity as ident, dock_pins, shared_login  # noqa: E402


class Snapshot(unittest.TestCase):
    def test_valid_identity(self):
        row = {"uid": 1000, "name": "owner", "display": "Owner", "enabled": True, "revision": 2}
        self.assertEqual(ident.snapshot(row)["revision"], 2)

    def test_rejects_disabled_or_unversioned(self):
        with self.assertRaises(ValueError):
            ident.snapshot({"uid": 1000, "name": "owner", "display": "Owner", "enabled": False, "revision": 1})
        with self.assertRaises(ValueError):
            ident.snapshot({"uid": 1000, "name": "owner", "display": "Owner", "enabled": True, "revision": 0})


class Authority(unittest.IsolatedAsyncioTestCase):
    async def test_identity_comes_from_the_login_database(self):
        async def ask(sql, values):
            self.assertEqual(values, {"uid": 1000, "name": "owner"})
            return [{"uid": 1000, "name": "owner", "display": "Owner", "enabled": True, "revision": 4}]
        self.assertEqual(await ident.get(ask, 1000, "owner"),
                         (200, {"revision": 4, "uid": 1000, "name": "owner", "display": "Owner", "enabled": True}))

    async def test_unknown_or_outage(self):
        async def missing(_sql, _values):
            return []
        async def down(_sql, _values):
            return None
        self.assertEqual(await ident.get(missing, 1000, "owner"), (403, None))
        self.assertEqual(await ident.get(down, 1000, "owner"), (503, None))


class Requests(unittest.TestCase):
    def setUp(self):
        from fastapi import FastAPI
        self.app = FastAPI()
        self.app.include_router(ident.router)
        self.asked = []

        async def ask(sql, values):
            self.asked.append(values)
            return [{"uid": 1000, "name": "owner", "display": "Owner", "enabled": True, "revision": 1}]
        me = mock.Mock(pw_name="owner")
        for patch in (mock.patch.object(shared_login, "SERVERS", ["one"]),
                      mock.patch.object(shared_login, "ask", ask),
                      mock.patch.object(dock_pins.pwd, "getpwuid", lambda _uid: me)):
            patch.start()
            self.addCleanup(patch.stop)

    def send(self, uid=1000, **scope):
        got = {}

        async def receive():
            return {"type": "http.request", "body": b""}

        async def send(message):
            got.setdefault("status", message.get("status"))
            got["body"] = message.get("body", b"")
        asyncio.run(self.app({"type": "http", "method": "GET", "path": ident.PATH, "query_string": b"",
                              "headers": [(b"x-uid", b"2000")], "server": ("/run/x", None), "client": None,
                              "peercred": (1, uid, uid), **scope}, receive, send))
        return got["status"], json.loads(got["body"])

    def test_header_cannot_choose_the_account(self):
        status, body = self.send()
        self.assertEqual(status, 200)
        self.assertEqual(self.asked[0], {"uid": 1000, "name": "owner"})
        self.assertEqual(body["name"], "owner")

    def test_tailnet_and_unknown_callers_get_nothing(self):
        self.assertEqual(self.send(mios_tailnet=True)[0], 404)
        self.assertEqual(self.send(uid=815)[0], 403)


if __name__ == "__main__":
    unittest.main()
