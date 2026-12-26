#!/usr/bin/env python3
# AI-hint: Task 1976 -- the pgvector backup / embed-backfill units float the DB port from [ports].pgvector and are confined (ProtectSystem=strict + tight ReadWritePaths); SSOT blocks and shipped units agree.
# AI-related: usr/share/mios/mios.toml, usr/lib/systemd/system/mios-pgvector-backup.service, usr/lib/systemd/system/mios-embed-backfill.service
"""Task 1976 checks (stdlib only)."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UNITS = ROOT / "usr/lib/systemd/system"
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["units"]


def directives(text, section):
    out, cur = {}, None
    for line in text.splitlines():
        m = re.match(r"\[(\w+)\]$", line)
        if m:
            cur = m.group(1)
        elif cur == section and "=" in line and not line.startswith("#"):
            k, v = line.split("=", 1)
            out.setdefault(k, []).append(v)
    return out


def ssot_values(unit, section, key):
    v = SSOT[unit][section]
    hits = [x for k, x in v.items() if k == key or k.startswith(key + "#")]
    return [i for x in hits for i in (x if isinstance(x, list) else [x])]


class PgvectorUnits(unittest.TestCase):
    def test_port_floated_in_file_and_ssot(self):
        text = (UNITS / "mios-pgvector-backup.service").read_text()
        self.assertIn("MIOS_PORTS_PGVECTOR=${MIOS_PORTS_PGVECTOR}", text)
        self.assertNotRegex(text, r"MIOS_PORTS_PGVECTOR=\d")
        env = ssot_values("mios-pgvector-backup.service", "Service", "Environment")
        self.assertIn("MIOS_PORTS_PGVECTOR=${MIOS_PORTS_PGVECTOR}", env)
        self.assertFalse([e for e in env if re.match(r"MIOS_PORTS_PGVECTOR=\d", e)])

    def test_backup_confined(self):
        d = directives((UNITS / "mios-pgvector-backup.service").read_text(), "Service")
        self.assertEqual(d["ProtectSystem"], ["strict"])
        rw = d["ReadWritePaths"][0].split()
        self.assertIn("/var/lib/mios", rw)
        self.assertNotIn("/", rw)
        self.assertNotIn("/etc", rw)
        self.assertEqual(ssot_values("mios-pgvector-backup.service", "Service", "ProtectSystem"), ["strict"])

    def test_embed_backfill_confined_and_not_listed_no_write(self):
        d = directives((UNITS / "mios-embed-backfill.service").read_text(), "Service")
        self.assertEqual(d["ProtectSystem"], ["strict"])
        self.assertEqual(d["ReadWritePaths"], ["/var/lib/mios"])
        toml_text = (ROOT / "usr/share/mios/mios.toml").read_text()
        self.assertNotRegex(toml_text, r'^\s*"mios-embed-backfill\.service",', re.M)

    def test_timers_paired_and_env_file_kept(self):
        for name in ("mios-pgvector-backup", "mios-embed-backfill"):
            self.assertIn(f"{name}.timer", SSOT)
            self.assertTrue((UNITS / f"{name}.timer").exists())
        self.assertIn("-/etc/mios/install.env",
                      ssot_values("mios-embed-backfill.service", "Service", "EnvironmentFile"))
        self.assertIn("-/etc/mios/install.env",
                      ssot_values("mios-account-sync.service", "Service", "EnvironmentFile"))

    def test_negative_self_check(self):
        # the matcher must reject a literal port and an unconfined unit
        bad = "[Service]\nEnvironment=MIOS_PORTS_PGVECTOR=8600\n"
        self.assertRegex(bad, r"MIOS_PORTS_PGVECTOR=\d")
        self.assertNotIn("ProtectSystem", directives(bad, "Service"))


if __name__ == "__main__":
    unittest.main()
