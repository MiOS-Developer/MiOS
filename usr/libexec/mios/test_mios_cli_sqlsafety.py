#!/usr/bin/env python3
# AI-hint: Standalone adversarial test that hostile text and identifiers never become SQL in mios-skills, mios-owui-bootstrap-admin, mios-cache-clear and mios_db_config.safe_ident.
# AI-doc: usr/share/doc/mios/manual/mios.md
# AI-related: usr/libexec/mios/mios-skills, usr/libexec/mios/mios-owui-bootstrap-admin, usr/libexec/mios/mios-cache-clear, usr/lib/mios/mios_db_config.py, tools/lib/miosd.sh
"""Adversarial SQL-injection integration test for the parameterized CLIs."""

import json
import os
import re
import sqlite3
import subprocess
import sys
import tempfile
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_MIOSD = os.path.join(_HERE, "..", "..", "..", "tools", "lib", "miosd.sh")
_fails = 0
EVIL = "x'); drop table alias; --"
EVIL2 = "global'; delete from person; --"

def check(name, cond, detail=""):
    global _fails
    if not cond:
        _fails += 1
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

def _tool(env, *args, stdin=""):
    r = subprocess.run([_MIOSD, *args], env={**os.environ, **env}, input=stdin,
                       capture_output=True, text=True, timeout=60)
    if r.returncode == 127:
        print(f"NOT RUN: {r.stderr.strip()}")
        sys.exit(77)
    return r

def t_skills():
    with tempfile.TemporaryDirectory() as tmp:
        db, log = os.path.join(tmp, "mios-db"), os.path.join(tmp, "log")
        with open(db, "w", encoding="utf-8") as f:
            f.write(f"#!/bin/sh\ncat >> '{log}'\necho >> '{log}'\necho '[]'\n")
        os.chmod(db, 0o755)

        def sent(*args, stdin="", rc=0):
            """The envelopes mios-db got from one command."""
            r = _tool({"MIOS_DB_BIN": db}, "mios-skills", *args, stdin=stdin)
            check(f"skills: {args[0]} exits {rc}", r.returncode == rc, r.stderr.strip())
            with open(log, encoding="utf-8") as f:
                got = [json.loads(line) for line in f if line.strip()]
            os.remove(log)
            return got

        template = {"name": EVIL, "body": {"steps": [EVIL]}, "status": EVIL2,
                    "source": EVIL, "description": EVIL2}
        cap = [*sent("delete", EVIL), *sent("retire", EVIL), *sent("show", EVIL, rc=1),
               *sent("import", "--source", "-", stdin=json.dumps(template))]
        sqls, params = [e["sql"] for e in cap], [e["params"] for e in cap]
        check("skills: captured DB calls", len(cap) == 5, str(len(cap)))
        check("skills: NO injected SQL in any statement",
              all("drop table" not in s.lower() and "delete from person" not in s.lower() for s in sqls))
        check("skills: name payload bound as a param", all(EVIL in p for p in params))
        check("skills: status payload bound as a param", params[-1:] and params[-1][4] == EVIL2)
        check("skills: statements use $-placeholders", all("$1" in s for s in sqls))

def t_sqlite_safe_ident():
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

    def test_bootstrap_admin_names_only_its_own_columns(self):
        hostile = ["email) VALUES ('x'); --", '"email" --', "x; DROP TABLE y", "unknown"]
        names = ["id", "name", "email", "role", *hostile]
        c = sqlite3.connect(self.db)
        c.execute("DROP TABLE user")
        c.execute("CREATE TABLE user(%s)" % ", ".join('"%s"' % n.replace('"', '""') for n in names))
        c.execute("CREATE TABLE auth(id, email, password, active)")
        c.commit()
        c.close()
        before = _dump(self.db)
        layer = os.path.join(self.tmp.name, "vendor.toml")
        absent = os.path.join(self.tmp.name, "absent")
        with open(layer, "w", encoding="utf-8") as f:
            f.write("[security.operator_tier]\nvalues = []\nlines = []\ntoggles = []\n"
                    f"[identity]\nusername = {json.dumps(EVIL)}\nemail = {json.dumps(EVIL2)}\n"
                    'default_password = "fixture password"\n')
        r = _tool({"MIOS_OWUI_DB": self.db, "MIOS_VENDOR_TOML": layer, "MIOS_HOST_TOML": absent,
                   "MIOS_USER_TOML": absent, "MIOS_VENDOR_TOML_D": absent, "MIOS_HOST_TOML_D": absent,
                   "MIOS_USER_TOML_D": absent, "MIOS_OPERATOR_PASSWORD": "", "MIOS_OWUI_ADMIN_PASSWORD": "",
                   "MIOS_OWUI_PASSWORD_FILE": os.path.join(self.tmp.name, "receipt"),
                   "MIOS_OWUI_API_KEY_FILE": os.path.join(self.tmp.name, "key")},
                  "mios-owui-bootstrap-admin")
        self.assertEqual(r.returncode, 0, r.stderr)
        after = _dump(self.db)
        [user], [auth] = after.pop("user"), after.pop("auth")
        self.assertEqual(user, (auth[0], EVIL, EVIL2, "admin", *[None] * len(hostile)))
        self.assertEqual((auth[1], auth[3]), (EVIL2, 1))
        self.assertEqual({**after, "user": [], "auth": []}, before)

    def test_no_raw_interpolation_left(self):
        pat = re.compile(r"""f(["'])[^\n]*\b(SELECT|INSERT|UPDATE|DELETE|PRAGMA)\b[^\n]*\{(?!safe_)""")
        with open(os.path.join(_HERE, "mios-cache-clear"), encoding="utf-8") as f:
            for i, line in enumerate(f, 1):
                if not line.lstrip().startswith("#"):
                    self.assertIsNone(pat.search(line), "%d %s" % (i, line.strip()))


def t_unittests():
    res = unittest.TextTestRunner(verbosity=2).run(
        unittest.defaultTestLoader.loadTestsFromTestCase(SqlSafety))
    check("unittest: SqlSafety", res.wasSuccessful())

def main():
    t_skills()
    t_sqlite_safe_ident()
    t_unittests()
    print(f"\n{'ok' if _fails == 0 else str(_fails) + ' FAILED'}")
    return 1 if _fails else 0

if __name__ == "__main__":
    sys.exit(main())
