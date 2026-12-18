#!/usr/bin/env python3
"""task 2091: every pg_isready / pg_dump probe in the unit tables floats its host."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
FLOATED = "${MIOS_NETWORK_LOOPBACK:-127.0.0.1}"


def bare_host_literals(cmd: str) -> list[str]:
    """Return `-h <ip>` literals in a pg probe command that are not floated."""
    return re.findall(r"-h\s+(?!\$\{)(\d{1,3}(?:\.\d{1,3}){3})", cmd)


def pg_commands(data: dict):
    for unit, tables in data.get("units", {}).items():
        svc = tables.get("Service", {}) if isinstance(tables, dict) else {}
        for key, val in svc.items():
            for line in (val if isinstance(val, list) else [val]):
                if isinstance(line, str) and re.search(r"pg_isready|pg_dump", line):
                    yield unit, key, line


class FloatPgIsready(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.data = tomllib.loads(TOML.read_text(encoding="utf-8"))
        cls.cmds = list(pg_commands(cls.data))

    def test_probes_exist(self):
        self.assertTrue(any(u == "mios-sys-env-refresh.service" for u, _, _ in self.cmds))

    def test_no_bare_loopback_in_any_probe(self):
        for unit, key, cmd in self.cmds:
            self.assertEqual(bare_host_literals(cmd), [], f"{unit} {key}")

    def test_sys_env_refresh_host_floats(self):
        cmd = self.data["units"]["mios-sys-env-refresh.service"]["Service"]["ExecStartPre"]
        self.assertIn(f"-h {FLOATED}", cmd)
        self.assertIn("-p ${MIOS_PORTS_PGVECTOR}", cmd)

    def test_negative_detector(self):
        self.assertEqual(bare_host_literals("pg_isready -q -h 127.0.0.1 -p 8432"), ["127.0.0.1"])
        self.assertEqual(bare_host_literals(f"pg_isready -q -h {FLOATED} -p 1"), [])


if __name__ == "__main__":
    unittest.main()
