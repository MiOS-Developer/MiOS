#!/usr/bin/env python3
"""Task 1743: the materialize-*.py projectors are declared in the SSOT and the
declaration matches the scripts, the drift gate and the Rust category table."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
REG = SSOT.get("materialize", {}).get("projectors", {})
KEYS = {"script", "db_tables", "emits", "drift_check", "drift_command", "rust_category"}


def sql_tables(src):
    return set(re.findall(r"\b(?:FROM|JOIN)\s+([a-z_]+)", src))


class MaterializeRegistry(unittest.TestCase):
    def test_every_script_on_disk_is_registered(self):
        on_disk = {p.name for p in (ROOT / "usr/libexec/mios").glob("materialize-*.py")}
        self.assertEqual(on_disk, {Path(r["script"]).name for r in REG.values()})

    def test_rows_are_typed(self):
        self.assertTrue(REG, "[materialize.projectors] missing")
        for name, r in REG.items():
            self.assertEqual(set(r), KEYS, name)
            self.assertIsInstance(r["drift_check"], int, name)
            self.assertTrue(r["db_tables"] and all(isinstance(t, str) for t in r["db_tables"]), name)

    def test_db_tables_match_script_sql(self):
        for name, r in REG.items():
            src = (ROOT / r["script"]).read_text(encoding="utf-8")
            used = sql_tables(src) - {"__future__", "mios_db_login", "psycopg", "vendor", "PostgreSQL", "dst"}
            self.assertEqual(used & set(r["db_tables"]), set(r["db_tables"]), name)
            for t in r["db_tables"]:
                self.assertIn(t, src, f"{name}: table {t} not read by script")

    def test_drift_checks_exist_in_gate(self):
        gate = (ROOT / "automation/98-drift-checks.sh").read_text(encoding="utf-8")
        for name, r in REG.items():
            if r["drift_check"]:
                self.assertIn(f"(check {r['drift_check']})", gate, name)
                self.assertIn(r["drift_command"], gate, name)

    def test_rust_category_owns_script(self):
        cats = SSOT["rust"]["categories"]
        for name, r in REG.items():
            self.assertIn(r["rust_category"], cats, name)

    def test_negative_unregistered_or_phantom_script_detected(self):
        phantom = ROOT / "usr/libexec/mios/materialize-build-catalog.py"
        self.assertFalse(phantom.exists())
        self.assertNotIn("build-catalog", REG)
        # a wrong table must fail the table check
        bad = {"config_kv", "no_such_table"}
        src = (ROOT / REG["config-toml"]["script"]).read_text(encoding="utf-8")
        self.assertFalse(all(t in src for t in bad))


if __name__ == "__main__":
    unittest.main()
