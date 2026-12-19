#!/usr/bin/env python3
"""task 3814: the SSOT side of off-Blade backups for the pinned stateful services.

[k3s.stateful.*] declares each service's data choice and backup; the timers that run
`miosd stateful-backup` take their schedule from it and restate nothing. Target
resolution, restore, verification and retention are tested in the binary
(src/mios-rs/miosd/src/stateful_backup.rs), not here.
"""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
STATEFUL = SSOT["k3s"]["stateful"]
SERVICES = {name: table for name, table in STATEFUL.items() if isinstance(table, dict)}


def problems(name, table, cfg=SSOT):
    """What is wrong with one [k3s.stateful.<name>] table and its units."""
    errs = []
    if table.get("service") not in cfg.get("services", {}):
        errs.append("unknown service")
    if table.get("data") not in ("pin", "replicate"):
        errs.append("bad data")
    if table.get("backup_target") != "other-blade":
        errs.append("backup not off-Blade")
    if int(table.get("backup_keep", 0)) < 1:
        errs.append("backup_keep")
    for key in ("state_path", "backup_source"):
        if not str(table.get(key, "")).startswith(("/var/", "/srv/")):
            errs.append(key)
    if name in cfg.get("k3s", {}).get("workloads", {}):
        errs.append("also a workload")
    units = cfg.get("units", {})
    timer = units.get(f"mios-stateful-backup-{name}.timer", {})
    service = units.get(f"mios-stateful-backup-{name}.service", {})
    env = "MIOS_K3S_STATEFUL_%s_BACKUP_SCHEDULE" % re.sub(r"\W", "_", name).upper()
    if timer.get("Timer", {}).get("OnCalendar") != "${%s}" % env:
        errs.append("timer restates or lacks the schedule")
    if timer.get("enable") is not True:
        errs.append("timer not enabled")
    commands = service.get("Service", {}).get("ExecStart", [])
    if not any(c.endswith(f"stateful-backup backup {name}") for c in commands):
        errs.append("no backup command")
    if not any(c.endswith(f"stateful-backup prune {name}") for c in commands):
        errs.append("no prune command")
    return errs


class Stateful(unittest.TestCase):
    def test_declared(self):
        self.assertEqual(sorted(SERVICES), ["forge", "pgvector"])
        for name, table in SERVICES.items():
            self.assertEqual(problems(name, table), [], name)
        self.assertGreaterEqual(STATEFUL["replicate_min_good_nodes"], 3)
        self.assertEqual(STATEFUL["block_storage"], "", "block storage waits for task_933")
        self.assertEqual(STATEFUL["transport"], "rsync-ssh")
        self.assertTrue(STATEFUL["store_dir"].startswith("/var/"))
        # A file copy of a running database does not restore: pgvector ships its dumps.
        pg = SERVICES["pgvector"]
        self.assertNotEqual(pg["backup_source"], pg["state_path"])
        after = SSOT["units"]["mios-stateful-backup-pgvector.service"]["Unit"]["After"]
        self.assertIn("mios-backup-pgvector.service", after)

    def test_negative(self):
        for name, key, value, expect in (
            ("pgvector", "data", "maybe", "bad data"),
            ("pgvector", "backup_target", "same-blade", "backup not off-Blade"),
            ("forge", "service", "nope", "unknown service"),
            ("forge", "backup_source", "/tmp/x", "backup_source"),
            ("forge", "backup_keep", 0, "backup_keep"),
        ):
            self.assertIn(expect, problems(name, dict(SERVICES[name], **{key: value})))
        # A service with no timer of its own is caught, as is a schedule typed into the unit.
        self.assertIn("timer not enabled", problems("other", SERVICES["forge"]))
        literal = {"k3s": SSOT["k3s"], "services": SSOT["services"], "units": dict(SSOT["units"])}
        literal["units"]["mios-stateful-backup-forge.timer"] = {
            "enable": True, "Timer": {"OnCalendar": SERVICES["forge"]["backup_schedule"]}}
        self.assertIn("timer restates or lacks the schedule",
                      problems("forge", SERVICES["forge"], literal))


if __name__ == "__main__":
    unittest.main()
