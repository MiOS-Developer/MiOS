#!/usr/bin/env python3
"""task_2500: the path that makes a person declared in the database a Linux login is documented.
Run: python3 tests/test-task-2500-database-backed-accounts-ship.py"""
import os
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DOC = os.path.join(ROOT, "docs/design/doc-postgresos-accounts.md")


class AccountPath(unittest.TestCase):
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
