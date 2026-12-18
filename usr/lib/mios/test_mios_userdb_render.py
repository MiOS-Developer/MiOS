#!/usr/bin/env python3
# AI-hint: Tests that mios-userdb-render makes the people of the login database resolve through nss-systemd: records written only when [accounts].apply names "userdb", never the owner, a local name, a service or a password, and only its own records removed.
# AI-related: /usr/libexec/mios/mios-userdb-render, /usr/lib/mios/mios_people.py, /usr/share/mios/mios.toml [accounts]
# AI-functions: TestRender
"""Run unprivileged: python3 usr/lib/mios/test_mios_userdb_render.py"""
import copy
import importlib.machinery
import importlib.util
import json
import os
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
path = ROOT / "usr/libexec/mios/mios-userdb-render"
spec = importlib.util.spec_from_loader("render", importlib.machinery.SourceFileLoader("render", str(path)))
render = importlib.util.module_from_spec(spec)
spec.loader.exec_module(render)
with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
    VENDOR = tomllib.load(f)


def row(name, uid, **kw):
    return {"name": name, "kind": "user", "uid": uid, "display": name.title(), "groups": ["wheel", "video"],
            "is_admin": False, "os_targets": ["linux"], "enabled": True, "meta": {}, **kw}


ROWS = [row("kabu", 1000), row("anna", 2001), row("bob", 2002, os_targets=["windows"]),
        row("cy", 2003, enabled=False), row("mios-cli-1", 2004), row("svc", 2005, kind="service"),
        row("etcuser", 2006)]


class TestRender(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        render.USERDB = os.path.join(tmp.name, "userdb")
        render.STATE = os.path.join(tmp.name, "state.json")
        self.data = copy.deepcopy(VENDOR)

    def go(self, check=False):
        return render.run(self.data, check, read=lambda: ROWS, local={"root", "etcuser"})

    def test_inert_by_default(self):
        lines, status = self.go()
        self.assertEqual(status, 0)
        self.assertTrue(any("anna.user" in l for l in lines))
        self.assertFalse(os.path.exists(render.USERDB))

    def test_apply_writes_only_wanted(self):
        self.data["accounts"]["apply"] = ["userdb"]
        self.go()
        self.assertEqual(os.listdir(render.USERDB), ["anna.user"])
        rec = json.load(open(os.path.join(render.USERDB, "anna.user")))
        self.assertEqual((rec["userName"], rec["uid"]), ("anna", 2001))
        self.assertNotIn("memberOf", rec)                 # wheel is not in [accounts].groups
        self.assertNotIn("privileged", rec)               # no password
        self.assertEqual(self.go()[0], ["Nothing to change"])

    def test_check_never_writes(self):
        self.data["accounts"]["apply"] = ["userdb"]
        self.go(check=True)
        self.assertFalse(os.path.exists(render.USERDB))

    def test_removes_only_its_own(self):
        self.data["accounts"]["apply"] = ["userdb"]
        self.go()
        other = os.path.join(render.USERDB, "hand.user")
        open(other, "w").write("{}")
        global ROWS
        saved, ROWS = ROWS, [r for r in ROWS if r["name"] != "anna"] 
        try:
            self.go()
        finally:
            ROWS = saved
        self.assertEqual(os.listdir(render.USERDB), ["hand.user"])

    def test_no_database_changes_nothing(self):
        lines, status = render.run(self.data, False, read=lambda: None, local=set())
        self.assertEqual(status, 4)


if __name__ == "__main__":
    unittest.main()
