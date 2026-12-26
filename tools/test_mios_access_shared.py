# AI-hint: Tests that the people (account rows) come from the shared login database when the machines share one, this machine's own copy first, and from the local pgvector otherwise.
# AI-related: usr/lib/mios/mios_access.py, usr/lib/mios/mios_db_login.py, usr/share/mios/mios.toml [shared_login]
# AI-functions: FakeCursor, FakeConn, fake_psycopg2, TestSharedLinks, TestFromDatabase
"""mios_access.from_database on a machine of the shared login database: a copy machine (the PS5) reads everyone from
its own streaming copy, although its local pgvector `account` table is empty."""
import json
import os
import sys
import tempfile
import types
import unittest
import unittest.mock
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_access  # noqa: E402

OWNER = {"name": "kabu", "uid": 1000, "kind": "user", "enabled": True, "password_hash": "$6$salt$hash"}
GABOO = {"name": "gaboo", "uid": 2000, "kind": "user", "enabled": True, "password_hash": "$6$salt$other"}
VIEW = {"ports": {"login_db": 8610},
        "shared_login": {"machine": "mios-ps5",
                         "machines": {"mios-b550": "100.118.113.43", "mios-x570": "100.125.31.103",
                                      "mios-ps5": "100.65.90.63"}}}


class FakeCursor:
    def __init__(self, rows):
        self.rows = rows

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False

    def execute(self, sql):
        self.sql = sql

    def fetchone(self):
        return [self.rows]


class FakeConn:
    def __init__(self, rows):
        self.rows, self.closed = rows, False

    def cursor(self):
        return FakeCursor(self.rows)

    def close(self):
        self.closed = True


def fake_psycopg2(answers):
    """A psycopg2 whose connect() answers each connection text with answers[link] (rows) or refuses it."""
    module = types.SimpleNamespace(Error=type("Error", (Exception,), {}), asked=[])

    def connect(link):
        module.asked.append(link)
        for host, rows in answers.items():
            if f"host={host} " in link:
                return FakeConn(rows)
        raise module.Error("refused")
    module.connect = connect
    return module


class TestSharedLinks(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.mkdtemp()
        Path(self.folder, "key").write_text("key")
        self.addCleanup(lambda: [os.remove(os.path.join(self.folder, f)) for f in os.listdir(self.folder)])

    def links(self, view):
        with unittest.mock.patch.object(mios_access.mios_toml, "base_view", return_value=view), \
             unittest.mock.patch.object(mios_access.mios_toml, "derive_ports", side_effect=lambda v: v):
            return mios_access._shared_links(self.folder)

    def test_own_copy_first_then_the_others_in_order(self):
        links = self.links(VIEW)
        self.assertEqual([link.split()[0] for link in links], ["host=mios-ps5", "host=mios-b550", "host=mios-x570"])
        self.assertIn("hostaddr=127.0.0.1", links[0])
        self.assertTrue(all(f"sslkey={self.folder}/key" in link for link in links))

    def test_no_shared_login_gives_none(self):
        self.assertEqual(self.links({"ports": {"login_db": 8610}, "shared_login": {"machine": "", "machines": {}}}), [])

    def test_an_unreadable_key_falls_back_to_the_local_database(self):
        with unittest.mock.patch.object(mios_access.os, "access", return_value=False):
            self.assertEqual(self.links(VIEW), [])

    def test_a_broken_layer_gives_none(self):
        with unittest.mock.patch.object(mios_access.mios_toml, "base_view", side_effect=ValueError("broken")):
            self.assertEqual(mios_access._shared_links(self.folder), [])


class TestFromDatabase(unittest.TestCase):
    def run_with(self, links, answers):
        pg = fake_psycopg2(answers)
        local = unittest.mock.Mock(return_value=types.SimpleNamespace(returncode=0, stdout="[]"))
        with unittest.mock.patch.object(mios_access, "_shared_links", return_value=links), \
             unittest.mock.patch.dict(sys.modules, {"psycopg2": pg}), \
             unittest.mock.patch.object(mios_access.subprocess, "run", local):
            return mios_access.from_database(), pg, local

    LINKS = ["host=mios-ps5 hostaddr=127.0.0.1", "host=mios-b550 hostaddr=100.118.113.43"]

    def test_a_copy_machine_reads_everyone_from_its_own_copy(self):
        found, pg, local = self.run_with(self.LINKS, {"mios-ps5": [OWNER, GABOO]})
        self.assertEqual([r["name"] for r in found], ["kabu", "gaboo"])
        self.assertEqual(len(pg.asked), 1)
        local.assert_not_called()           # the empty local pgvector is never asked

    def test_the_next_machine_answers_when_the_own_copy_is_down(self):
        found, pg, _ = self.run_with(self.LINKS, {"mios-b550": [OWNER]})
        self.assertEqual([r["name"] for r in found], ["kabu"])
        self.assertEqual(len(pg.asked), 2)

    def test_rows_as_json_text_are_read_too(self):
        found, _, _ = self.run_with(self.LINKS, {"mios-ps5": json.dumps([OWNER])})
        self.assertEqual([r["name"] for r in found], ["kabu"])

    def test_nobody_answering_takes_no_access_away(self):
        found, _, local = self.run_with(self.LINKS, {})
        self.assertIsNone(found)
        local.assert_not_called()

    def test_without_the_owner_nothing_counts(self):
        found, _, _ = self.run_with(self.LINKS, {"mios-ps5": [GABOO]})
        self.assertIsNone(found)

    def test_without_shared_login_the_local_pgvector_answers(self):
        pg = fake_psycopg2({})
        local = unittest.mock.Mock(return_value=types.SimpleNamespace(returncode=0, stdout=json.dumps([OWNER])))
        with unittest.mock.patch.object(mios_access, "_shared_links", return_value=[]), \
             unittest.mock.patch.dict(sys.modules, {"psycopg2": pg}), \
             unittest.mock.patch.object(mios_access.subprocess, "run", local):
            found = mios_access.from_database()
        self.assertEqual([r["name"] for r in found], ["kabu"])
        self.assertEqual(pg.asked, [])
        local.assert_called_once()


if __name__ == "__main__":
    unittest.main()
