#!/usr/bin/env python3
"""Task 3447: streaming hardware requirements are declared in the SSOT and
hardware-dependent containers are never classified as generic service-plane only."""
import copy
import pathlib
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SSOT = ROOT / "usr/share/mios/mios.toml"
GENERIC = {"service-plane"}


def load():
    with open(SSOT, "rb") as f:
        return tomllib.load(f)


def audit(d, container=None):
    """Return a list of actionable prerequisite failures (empty = consistent)."""
    errs = []
    req = d.get("streaming", {}).get("requirements")
    if not req:
        return ["[streaming.requirements] is not declared"]
    name = container or req["container"]
    unit = d.get("containers", {}).get(name, {}).get("Container", {})
    add = unit.get("AddDevice", [])
    add = [add] if isinstance(add, str) else add
    for dev in req["devices"]:
        if dev not in add:
            errs.append(f"{name} does not add required device {dev}")
    for dev in add:
        if dev.startswith("/dev/") and dev not in req["devices"]:
            errs.append(f"{name} adds undeclared device {dev}")
    caps = d["blade"]["requires"].get(name, [])
    if not set(caps) - GENERIC:
        errs.append(f"{name} is hardware-dependent but classified only {sorted(caps)}")
    if req["capability"] not in caps:
        errs.append(f"{name} is not gated on {req['capability']}")
    if req["capability"] not in d["blade"]["hardware_caps"]:
        errs.append(f"{req['capability']} has no hardware proof in [blade.hardware_caps]")
    if req.get("software_encoding", {}).get("supported") is not False:
        errs.append("software_encoding must be declared unsupported until verified")
    if "{missing}" not in req.get("on_missing", ""):
        errs.append("on_missing must name the missing prerequisite")
    return errs


class StreamingHardware(unittest.TestCase):
    def test_declared_and_consistent(self):
        self.assertEqual(audit(load()), [])

    def test_cdi_and_vendor_resolve(self):
        d = load()
        req = d["streaming"]["requirements"]
        self.assertEqual(d["gpu"]["cdi"]["nvidia"]["device"], "nvidia.com/gpu=all")
        self.assertEqual(req["cdi_device"], "gpu.cdi.nvidia.device")
        self.assertIn(req["cdi_vendor"], d["streaming"]["encoder"]["vendors"])

    def test_guest_gets_no_capability(self):
        d = load()
        cap = d["streaming"]["requirements"]["capability"]
        for arche in ("headless", "controller", "endpoint"):
            self.assertNotIn(cap, d["blade"]["archetypes"][arche])

    def test_negative_service_plane_only_rejected(self):
        d = copy.deepcopy(load())
        d["blade"]["requires"]["mios-sunshine"] = ["service-plane"]
        errs = audit(d)
        self.assertTrue(any("classified only" in e for e in errs), errs)

    def test_negative_missing_device_rejected(self):
        d = copy.deepcopy(load())
        d["containers"]["mios-sunshine"]["Container"]["AddDevice"] = ["/dev/dri"]
        errs = audit(d)
        self.assertTrue(any("/dev/uinput" in e for e in errs), errs)

    def test_negative_software_fallback_rejected(self):
        d = copy.deepcopy(load())
        d["streaming"]["requirements"]["software_encoding"]["supported"] = True
        self.assertTrue(audit(d))


if __name__ == "__main__":
    unittest.main()
