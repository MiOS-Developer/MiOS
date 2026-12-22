#!/usr/bin/env python3
# AI-hint: Hostile table names never reach SQL in mios-cache-clear or through mios_db_config.safe_ident.
# AI-doc: usr/share/doc/mios/manual/mios.md
"""Adversarial SQL-injection integration test for the WS-A3 parameterized CLIs."""

import os
import sys

_HERE = os.path.dirname(os.path.abspath(__file__))
_fails = 0

def check(name, cond, detail=""):
    global _fails
    if not cond:
        _fails += 1
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

def t_sqlite_safe_ident():
    import sqlite3
    sys.path.insert(0, os.path.join(_HERE, "..", "..", "lib", "mios"))
    from mios_db_config import safe_ident

    allowlist = frozenset({"chat", "file", "knowledge", "user", "email", "role"})

    # Positive Control 1: valid table name executes cleanly
    conn = sqlite3.connect(":memory:")
    conn.execute("CREATE TABLE chat (id TEXT, text TEXT);")
    valid_tbl = safe_ident("chat", allowlist)
    cur = conn.cursor()
    cur.execute(f"INSERT INTO {valid_tbl} VALUES ('1', 'hello');")
    res = cur.execute(f"SELECT COUNT(*) FROM {valid_tbl}").fetchone()[0]
    check("sqlite safe_ident: positive control valid table executes cleanly", res == 1)

    # Positive Control 2: valid column name passes validator
    valid_col = safe_ident("role", allowlist)
    check("sqlite safe_ident: valid column passes validator", valid_col == "role")

    # Negative Control 1: planted SQL injection payload raises ValueError BEFORE execute()
    evil_table = "x; DROP TABLE chat; --"
    raised_table = False
    try:
        safe_ident(evil_table, allowlist)
    except ValueError as e:
        raised_table = True
        check("sqlite safe_ident: planted table injection rejected", "Invalid SQL identifier format" in str(e))
    check("sqlite safe_ident: injection prevented before execute()", raised_table is True)

    # Negative Control 2: valid identifier format NOT in allowlist is rejected
    unauthorized_table = "unauthorized_secret_table"
    raised_unauth = False
    try:
        safe_ident(unauthorized_table, allowlist)
    except ValueError as e:
        raised_unauth = True
        check("sqlite safe_ident: unauthorized table rejected", "not in schema allowlist" in str(e))
    check("sqlite safe_ident: allowlist membership enforced", raised_unauth is True)

    # Negative Control 3: planted malformed column injection payload raises ValueError
    evil_col = "email) VALUES ('evil'); --"
    raised_col = False
    try:
        safe_ident(evil_col, allowlist)
    except ValueError as e:
        raised_col = True
        check("sqlite safe_ident: malformed column injection rejected", "Invalid SQL identifier format" in str(e))
    check("sqlite safe_ident: column injection payload rejected", raised_col is True)

import re
import sqlite3
import subprocess
import tempfile
import unittest


def _heredoc_python(path):
    text = open(path, encoding="utf-8").read()
    m = re.search(r"python3 - <<'EOF'\n(.*?)\nEOF\n", text, re.S)
    assert m, "quoted heredoc not found in " + path
    return m.group(1)


def _mkdb(path):
    c = sqlite3.connect(path)
    c.executescript("CREATE TABLE chat(id); INSERT INTO chat VALUES('1'),('2');"
                    "CREATE TABLE user(id); INSERT INTO user VALUES('u');"
                    "CREATE TABLE y(id); INSERT INTO y VALUES('keep');")
    c.commit()
    c.close()


def _dump(path):
    c = sqlite3.connect(path)
    out = {t: c.execute('SELECT * FROM "%s"' % t).fetchall()
           for (t,) in c.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}
    c.close()
    return out


class SqlSafety(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.db = os.path.join(self.tmp.name, "t.db")
        _mkdb(self.db)

    def tearDown(self):
        self.tmp.cleanup()

    def _run_clear(self, src):
        return subprocess.run([sys.executable, "-I", "-c", src],
                              env={"OWUI_DB": self.db, "PATH": os.environ.get("PATH", "")},
                              capture_output=True, text=True)

    def test_safe_ident(self):
        t_sqlite_safe_ident()
        self.assertEqual(_fails, 0)

    def test_cache_clear_valid(self):
        src = _heredoc_python(os.path.join(_HERE, "mios-cache-clear"))
        r = self._run_clear(src)
        self.assertEqual(r.returncode, 0, r.stderr)
        d = _dump(self.db)
        self.assertEqual(d["chat"], [])
        self.assertEqual(d["user"], [("u",)])
        self.assertEqual(d["y"], [("keep",)])

    def test_cache_clear_hostile_refused(self):
        src = _heredoc_python(os.path.join(_HERE, "mios-cache-clear"))
        for evil in ("x; DROP TABLE y", '"x" --'):
            before = _dump(self.db)
            bad = src.replace('"tag",', "%r," % evil, 1)
            self.assertNotEqual(bad, src)
            r = self._run_clear(bad)
            self.assertEqual(r.returncode, 2, r.stderr)
            self.assertEqual(_dump(self.db), before)  # nothing ran, even for valid earlier tables
