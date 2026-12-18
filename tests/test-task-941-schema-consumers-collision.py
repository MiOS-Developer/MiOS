#!/usr/bin/env python3
"""task_941: the schema-consumers gate must not infer liveness from a bare name.

Contract under test (declared consumer manifest): `-- consumer: <table> <file>`
lines in schema-init.sql. A declared table is live only when its row names a tracked,
non-doc/config/generated file that addresses the table in access shape (SQL
keyword position with an optional schema qualifier, or a quoted name). A table
with no row and no [schema].unconsumed entry is dead, whatever words occur
elsewhere in the tree. Runs the gate against scratch git trees; no database.
"""
import os
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "tools", "check-testhygiene.py")

SCHEMA = """CREATE SCHEMA IF NOT EXISTS mios_x;
CREATE TABLE IF NOT EXISTS mios_x.live_t (id int);
CREATE TABLE IF NOT EXISTS items (id int);
CREATE TABLE IF NOT EXISTS zqxvk9 (id int);
"""
# Both dead tables collide with text elsewhere: the common word in prose AND in
# SQL position of an unrelated statement, the nonsense name in a comment.
READER = """# list items from the queue; zqxvk9 is mentioned here only in a comment
q = "SELECT c.id FROM mios_x.users u JOIN mios_x.live_t c ON c.id = u.id"
other = "SELECT * FROM items_view; UPDATE items SET id = 1"
"""


def run_gate(files, manifest):
    with tempfile.TemporaryDirectory(prefix="mios-t941-") as d:
        def put(rel, text):
            p = os.path.join(d, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            open(p, "w").write(text)
        put("usr/share/mios/postgres/schema-init.sql", SCHEMA + manifest)
        put("usr/share/mios/mios.toml", "[schema]\nunconsumed = []\n")
        for rel, text in files.items():
            put(rel, text)
        subprocess.run(["git", "init", "-q", d], check=True)
        subprocess.run(["git", "-C", d, "add", "-A"], check=True)
        env = dict(os.environ, MIOS_DRIFT_ROOT=d)
        r = subprocess.run(["python3", GATE, "schema-consumers"], env=env,
                           capture_output=True, text=True)
        return r.returncode, r.stdout + r.stderr


LIVE_ROW = "-- consumer: mios_x.live_t usr/libexec/reader.py\n"


class SchemaConsumersCollision(unittest.TestCase):
    def test_collisions_flagged_and_qualified_live(self):
        rc, out = run_gate({"usr/libexec/reader.py": READER},
                           LIVE_ROW)
        self.assertEqual(rc, 1, out)
        self.assertIn("items has no", out)       # common-word dead table
        self.assertIn("zqxvk9 has no", out)      # nonsense dead table
        self.assertNotIn("live_t has no", out)   # schema-qualified, manifest-backed

    def test_clean_tree_passes_with_registry(self):
        reg = ('[schema]\nunconsumed = [{ table = "items", reason = "t" },'
               ' { table = "zqxvk9", reason = "t" }]\n')
        rc, out = run_gate_raw(reg, LIVE_ROW)
        self.assertEqual(rc, 0, out)

    def test_manifest_file_that_does_not_address_table_fails(self):
        rc, out = run_gate({"usr/libexec/reader.py": "print('nothing here')\n"},
                           LIVE_ROW)
        self.assertEqual(rc, 1, out)
        self.assertIn("live_t", out)

    def test_manifest_row_for_undeclared_table_fails(self):
        rows = LIVE_ROW + "-- consumer: ghost usr/libexec/reader.py\n"
        rc, out = run_gate({"usr/libexec/reader.py": READER},
                           rows)
        self.assertEqual(rc, 1, out)
        self.assertIn("ghost", out)


def run_gate_raw(toml, manifest):
    """Like run_gate but with the whole mios.toml given (clean-tree case)."""
    with tempfile.TemporaryDirectory(prefix="mios-t941-") as d:
        for rel, text in {
            "usr/share/mios/postgres/schema-init.sql": SCHEMA + manifest,
            "usr/share/mios/mios.toml": toml,
            "usr/libexec/reader.py": READER,
        }.items():
            p = os.path.join(d, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            open(p, "w").write(text)
        subprocess.run(["git", "init", "-q", d], check=True)
        subprocess.run(["git", "-C", d, "add", "-A"], check=True)
        r = subprocess.run(["python3", GATE, "schema-consumers"],
                           env=dict(os.environ, MIOS_DRIFT_ROOT=d),
                           capture_output=True, text=True)
        return r.returncode, r.stdout + r.stderr


if __name__ == "__main__":
    unittest.main()
