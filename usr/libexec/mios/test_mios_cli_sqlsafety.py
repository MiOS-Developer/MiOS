#!/usr/bin/env python3
# AI-hint: Checks that mios-cache-clear empties only its own tables, that a hostile table name stops it before any statement, and that mios_db_config.safe_ident lets only a known plain identifier into SQL.
# AI-doc: usr/share/doc/mios/manual/mios.md
# AI-related: usr/libexec/mios/mios-cache-clear, usr/lib/mios/mios_db_config.py
"""Hostile identifiers never become SQL in the scripts that clear Open WebUI's database."""

import os
import re
import sqlite3
import subprocess
import sys
import tempfile
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(_HERE, "..", "..", "lib", "mios"))
from mios_db_config import safe_ident  # noqa: E402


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

    def test_only_a_known_plain_identifier_is_safe(self):
        known = frozenset({"chat", "file", "knowledge", "user", "email", "role"})
        self.assertEqual([safe_ident(name, known) for name in ("chat", "role")], ["chat", "role"])
        for bad, why in (("x; DROP TABLE chat; --", "Invalid SQL identifier format"),
                         ("email) VALUES ('evil'); --", "Invalid SQL identifier format"),
                         ("unauthorized_secret_table", "not in schema allowlist")):
            with self.assertRaisesRegex(ValueError, why):
                safe_ident(bad, known)

    def test_no_raw_interpolation_left(self):
        pat = re.compile(r"""f(["'])[^\n]*\b(SELECT|INSERT|UPDATE|DELETE|PRAGMA)\b[^\n]*\{(?!safe_)""")
        with open(os.path.join(_HERE, "mios-cache-clear"), encoding="utf-8") as f:
            for i, line in enumerate(f, 1):
                if not line.lstrip().startswith("#"):
                    self.assertIsNone(pat.search(line), "%d %s" % (i, line.strip()))


if __name__ == "__main__":
    unittest.main()
