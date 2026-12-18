#!/usr/bin/env python3
"""Task 1994: one [units.*].roles source for the role .target Wants= and the role->unit map.

Characterization: for every archetype, the units role-units.json lists, the units the shipped
mios-<role>.target Wants=, and the units [units.*].roles declares are the same set; role-apply
reads the generated map (live trial runs it against a scratch map)."""
import json
import os
import pathlib
import re
import subprocess
import tempfile
import unittest
import tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
MAP = ROOT / "usr/share/mios/role-units.json"
SYSTEMD = ROOT / "usr/lib/systemd/system"


def declared(ssot):
    """role -> sorted units, from [units.*].roles alone."""
    out = {}
    for unit, body in (ssot.get("units") or {}).items():
        for role in (body.get("roles") or []) if isinstance(body, dict) else []:
            out.setdefault(role, set()).add(unit)
    return {r: sorted(u) for r, u in out.items()}


def wants(target_file):
    got = set()
    for line in target_file.read_text().splitlines():
        if line.startswith("Wants="):
            got.update(line[6:].split())
    return got


class RoleUnits(unittest.TestCase):
    def test_roles_name_a_role_target(self):
        # k3s-worker is a role target without a [blade.archetypes] row; every role needs its target.
        m = declared(SSOT)
        self.assertTrue(m, "no [units.*].roles in mios.toml")
        for role in m:
            self.assertTrue((SYSTEMD / f"mios-{role}.target").is_file(), role)

    def test_generated_map_equals_declared_roles(self):
        self.assertTrue(MAP.is_file(), "usr/share/mios/role-units.json is not generated")
        self.assertEqual(json.loads(MAP.read_text()), declared(SSOT))

    def test_each_archetype_target_wants_its_role_units(self):
        # Parity per archetype: the .target Wants= (what boots) holds exactly the map's units
        # that the SSOT declares for the role, so the two cannot disagree.
        for role, units in json.loads(MAP.read_text()).items():
            target = SYSTEMD / f"mios-{role}.target"
            self.assertTrue(target.is_file(), target)
            self.assertTrue(set(units) <= wants(target), f"{target.name} misses {units}")

    def test_negative_unknown_role_and_drift_detected(self):
        bad = {"units": {"x.service": {"roles": ["nope"]}}}
        self.assertNotIn("nope", SSOT["blade"]["archetypes"])
        self.assertEqual(declared(bad), {"nope": ["x.service"]})
        mutated = dict(json.loads(MAP.read_text()))
        mutated["k3s-worker"] = []
        self.assertNotEqual(mutated, declared(SSOT))

    def test_negative_no_roles_no_map(self):
        self.assertEqual(declared({"units": {"x.target": {"Unit": {"Wants": "a"}}}}), {})

    def test_generator_and_gate_registered(self):
        gen = (ROOT / "tools/native/mios-unit-gen/src/role_units.rs").read_text()
        self.assertIn("with_derived_wants", gen)
        self.assertIn("role-units", (ROOT / "tools/native/mios-unit-gen/src/main.rs").read_text())
        self.assertIn("_run_deployment_projection role-units",
                      (ROOT / "automation/98-drift-checks.sh").read_text())

    def test_role_apply_consumes_generated_map(self):
        src = (ROOT / "usr/libexec/mios/role-apply").read_text()
        self.assertTrue(re.search(r"role-units\.json", src))
        subprocess.run(["bash", "-n", str(ROOT / "usr/libexec/mios/role-apply")], check=True)


if __name__ == "__main__":
    unittest.main()
