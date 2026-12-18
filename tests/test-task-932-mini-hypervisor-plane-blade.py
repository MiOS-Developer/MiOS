#!/usr/bin/env python3
"""task_932: the Blade-vs-Edge-vs-Node boundary and the four role shapes live in the SSOT.

check_placement() is the one gate other lanes call: it refuses a CORE service
on a plain hosted node and any hardware-facing role off a Blade.
"""
import copy
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SHAPES = ["universal-per-blade", "singleton-across-blades", "blade-or-edge-only", "any-node"]


def load(path=ROOT / "usr/share/mios/mios.toml"):
    with open(path, "rb") as fh:
        return tomllib.load(fh)


def check_placement(ssot, service, node_kind):
    """Return a list of violations for placing `service` on `node_kind`."""
    blade = ssot.get("blade", {})
    errs = []
    if node_kind not in blade.get("node_kinds", {}):
        return [f"unknown node kind {node_kind!r}"]
    shapes = blade.get("shapes", {})
    owners = [s for s, svcs in blade.get("shape_services", {}).items() if service in svcs]
    if not owners:
        return []  # undeclared services are any-node
    for shape in owners:
        if node_kind not in shapes.get(shape, {}).get("hosts", []):
            errs.append(f"{service} is {shape}: not allowed on a {node_kind}")
    return errs


def check_ssot(ssot):
    errs = []
    blade = ssot.get("blade", {})
    shapes = blade.get("shapes", {})
    if sorted(shapes) != sorted(SHAPES):
        errs.append(f"shapes must be exactly {SHAPES}, got {sorted(shapes)}")
    kinds = set(blade.get("node_kinds", {}))
    for name, sh in shapes.items():
        if not set(sh.get("hosts", [])) <= kinds or not sh.get("hosts"):
            errs.append(f"{name}: hosts not within node_kinds")
    for name in ("universal-per-blade", "singleton-across-blades"):
        if shapes.get(name, {}).get("hosts") != ["blade"]:
            errs.append(f"{name} must be Blade-only")
    if "node" in shapes.get("blade-or-edge-only", {}).get("hosts", []):
        errs.append("blade-or-edge-only admits a plain node")
    anyn = shapes.get("any-node", {})
    if "quorum-member" not in anyn.get("roles", []) or anyn.get("quorum_external_arbiter") is not False:
        errs.append("quorum must be any-node with no external arbiter")
    for shape in blade.get("shape_services", {}):
        if shape not in shapes:
            errs.append(f"shape_services names unknown shape {shape}")
    gpu = ssot.get("metal", {}).get("gpu", {})
    for key in ("assignments", "arbitration"):
        if key in gpu:
            errs.append(f"[metal.gpu].{key} has no binder (declare one or remove it)")
    if gpu.get("removed") is None:
        errs.append("[metal.gpu] removal is not recorded")
    metal = ssot.get("metal", {})
    if metal.get("scope") != "per-blade" or metal.get("implies_peers") is not False:
        errs.append("[metal] must be per-blade with implies_peers = false")
    return errs


class Task932(unittest.TestCase):
    def setUp(self):
        self.ssot = load()

    def test_ssot_is_consistent(self):
        self.assertEqual(check_ssot(self.ssot), [])

    def test_core_service_refused_on_plain_node(self):
        self.assertTrue(check_placement(self.ssot, "mios-pgvector", "node"))
        self.assertEqual(check_placement(self.ssot, "mios-pgvector", "blade"), [])
        self.assertEqual(check_placement(self.ssot, "mios-pgvector", "edge"), [])

    def test_hardware_role_blade_only_and_general_anywhere(self):
        self.assertTrue(check_placement(self.ssot, "mios-hostapd", "edge"))
        self.assertEqual(check_placement(self.ssot, "mios-hostapd", "blade"), [])
        self.assertEqual(check_placement(self.ssot, "mios-open-webui", "node"), [])

    def test_unknown_kind_refused(self):
        self.assertTrue(check_placement(self.ssot, "mios-pgvector", "vm"))

    def test_negative_mutations_are_caught(self):
        bad = copy.deepcopy(self.ssot)
        bad["blade"]["shapes"]["blade-or-edge-only"]["hosts"].append("node")
        self.assertTrue(check_ssot(bad))
        bad = copy.deepcopy(self.ssot)
        bad["metal"]["gpu"]["arbitration"] = "static"
        self.assertTrue(check_ssot(bad))
        bad = copy.deepcopy(self.ssot)
        bad["blade"]["shapes"]["any-node"]["quorum_external_arbiter"] = True
        self.assertTrue(check_ssot(bad))
        bad = copy.deepcopy(self.ssot)
        del bad["blade"]["shapes"]["singleton-across-blades"]
        self.assertTrue(check_ssot(bad))

    def test_metal_enabled_is_per_blade(self):
        one = copy.deepcopy(self.ssot)
        one["metal"]["enabled"] = True
        self.assertEqual(check_ssot(one), [])
        self.assertFalse(self.ssot["metal"]["implies_peers"])


if __name__ == "__main__":
    unittest.main()
