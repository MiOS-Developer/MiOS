#!/usr/bin/env python3
# AI-hint: Task 2061: a [ports] key emits MIOS_PORTS_<KEY> always, and the legacy MIOS_PORT_<x> / MIOS_<x>_PORT pair only when reference/alias-derivation.tsv lists it.
# AI-related: usr/share/mios/reference/alias-derivation.tsv, usr/lib/mios/mios_toml.py, tools/native/mios-resolver/src/names.rs
"""Run as `python3 tests/test-task-2061-collapse-ports-triple-emission.py`."""
import os
import re
import sys
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
sys.path.insert(0, os.path.join(ROOT, "usr", "lib", "mios"))
import mios_toml  # noqa: E402

try:
    import tomllib
except ImportError:  # pragma: no cover
    import tomli as tomllib

TSV = os.path.join(ROOT, "usr/share/mios/reference/alias-derivation.tsv")


def read(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8") as fh:
        return fh.read()


def rows():
    out = {}
    for line in read("usr/share/mios/reference/alias-derivation.tsv").splitlines():
        cols = line.split("\t")
        if not line.startswith("#") and len(cols) >= 2:
            out[cols[0]] = cols[1]
    return out


class PortAliasCollapse(unittest.TestCase):
    def test_table_exists_and_rows_are_real_ports(self):
        self.assertTrue(os.path.isfile(TSV))
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            ports = tomllib.load(fh)["ports"]
        table = rows()
        self.assertTrue(table)
        for key in table:
            self.assertIn(key, ports, key)

    def test_listed_port_keeps_both_legacy_names(self):
        self.assertEqual(mios_toml.get_aliases("ports.llm_light"),
                         ["MIOS_PORT_LLM_LIGHT", "MIOS_LLM_LIGHT_PORT"])

    def test_service_rename_is_a_table_row_not_code(self):
        self.assertEqual(rows()["guacamole_web"], "GUACAMOLE")
        self.assertEqual(mios_toml.get_aliases("ports.guacamole_web"),
                         ["MIOS_PORT_GUACAMOLE", "MIOS_GUACAMOLE_PORT"])
        self.assertNotIn("GUACAMOLE_WEB", read("usr/lib/mios/mios_toml.py").split("def get_aliases")[1].split("image.sidecars")[0])

    def test_unlisted_ports_emit_no_legacy_names(self):
        for key in ("vnc", "ssh", "rdp", "node", "no_such_port"):
            self.assertEqual(mios_toml.get_aliases(f"ports.{key}"), [], key)
        self.assertEqual(mios_toml.get_aliases("ports.categories.agent.base"), [])

    def test_baseline_shrank_and_keeps_canonical_form(self):
        base = read("usr/share/mios/reference/env-baseline.txt")
        self.assertIn("MIOS_PORTS_VNC=", base)
        self.assertNotIn("\nMIOS_PORT_VNC=", base)
        self.assertNotIn("\nMIOS_VNC_PORT=", base)
        self.assertIn("\nMIOS_PORT_LLM_LIGHT=", base)
        self.assertLess(len(re.findall(r"^MIOS_PORT_", base, re.M)), 20)

    def test_projection_has_no_input_alias_for_dropped_port(self):
        sh = read("automation/lib/globals.sh")
        self.assertIn("_mios_input MIOS_PORTS_LLM_LIGHT MIOS_PORT_LLM_LIGHT MIOS_LLM_LIGHT_PORT", sh)
        self.assertNotIn("MIOS_PORT_VNC", sh)

    def test_rust_emitter_reads_the_same_table(self):
        src = read("tools/native/mios-resolver/src/names.rs")
        self.assertIn("reference/alias-derivation.tsv", src)
        self.assertNotIn('"GUACAMOLE_WEB"', src.split("fn get_aliases")[1].split("image.sidecars")[0])


if __name__ == "__main__":
    unittest.main()
