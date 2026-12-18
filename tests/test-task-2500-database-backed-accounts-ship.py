#!/usr/bin/env python3
"""task_2500: a person declared in the database becomes a Linux login, and the path to active is documented.
Run: python3 tests/test-task-2500-database-backed-accounts-ship.py"""
import importlib.machinery
import importlib.util
import os
import pwd
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DOC = os.path.join(ROOT, "docs/design/doc-postgresos-accounts.md")


def load_sync():
    sys.path.insert(0, os.path.join(ROOT, "usr/libexec/mios"))
    path = os.path.join(ROOT, "usr/libexec/mios/mios-account-sync")
    loader = importlib.machinery.SourceFileLoader("mios_account_sync", path)
    spec = importlib.util.spec_from_loader("mios_account_sync", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def person(name, uid, **kw):
    base = {"name": name, "uid": uid, "display": name, "linux": True, "admin": False,
            "groups": set(), "services": set(), "tailscale": "", "password": ""}
    base.update(kw)
    return base


def login(name, uid):
    return pwd.struct_passwd((name, "x", uid, uid, "", f"/home/{name}", "/bin/bash"))


OWNER = login("mios", 1000)


class AccountPath(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.sync = load_sync()

    def plan(self, people, logins=(OWNER,), open_database=False):
        return self.sync.plan(people, list(logins), {}, {}, set(), [], open_database)

    def test_declared_person_gets_useradd(self):
        steps = self.plan([person("alice", 2001, admin=True)])
        cmds = [s[2] for s in steps if s[2]]
        self.assertIn(["useradd", "-m", "-U", "-u", "2001", "-c", "alice", "alice"], cmds)

    def test_owner_and_system_uid_untouched(self):
        steps = self.plan([person("mios", 1000), person("svc", 500)])
        self.assertEqual([s for s in steps if s[2]], [])

    def test_windows_only_person_skipped(self):
        self.assertEqual(self.plan([person("bob", 2002, linux=False)]), [])

    def test_taken_uid_refused(self):
        steps = self.plan([person("carol", 2003)], logins=(OWNER, login("dave", 2003)))
        self.assertFalse([s for s in steps if s[2] and s[2][0] == "useradd"])

    def test_open_database_blocks_non_admin(self):
        steps = self.plan([person("erin", 2004)], open_database=True)
        self.assertFalse([s for s in steps if s[2]])

    def test_change_login_refuses_owner(self):
        self.assertFalse(self.sync.change_login("root", ["true"]))

    def test_doc_describes_shipped_leg(self):
        doc = open(DOC, encoding="utf-8").read()
        self.assertIn("mios-account-sync", doc)
        self.assertIn('[accounts].apply', doc)
        self.assertIn('"logins"', doc)

    def test_doc_names_removed_renderer_only_as_removed(self):
        doc = open(DOC, encoding="utf-8").read()
        self.assertIn("was removed", doc)


if __name__ == "__main__":
    unittest.main()
