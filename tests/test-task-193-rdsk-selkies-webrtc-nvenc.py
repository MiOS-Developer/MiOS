#!/usr/bin/env python3
# AI-hint: task_193 Selkies WebRTC+NVENC lane: SSOT gate, GPU-conditional unit, VNC fallback kept.
# AI-related: usr/share/mios/mios.toml
"""Verifies [remote.selkies] and [containers.mios-selkies] in mios.toml."""
from pathlib import Path
import copy
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
TOML = ROOT / "usr/share/mios/mios.toml"


def check(d):
    """Return a list of problems with the Selkies lane; empty means valid."""
    errs = []
    sk = d.get("remote", {}).get("selkies")
    if not sk:
        return ["missing [remote.selkies]"]
    if not isinstance(sk.get("enabled"), bool):
        errs.append("enabled gate must be a bool")
    if sk.get("mode") not in ("auto", "always", "off"):
        errs.append("bad mode")
    if sk.get("fallback") not in d.get("remote", {}).get("transports", {}):
        errs.append("fallback is not a declared transport")
    c = d.get("containers", {}).get("mios-selkies")
    if not c:
        return errs + ["missing [containers.mios-selkies]"]
    if sk.get("mode") == "auto" and c["Unit"].get("ConditionPathExists") != sk.get("gpu_device"):
        errs.append("auto mode needs the unit gated on gpu_device")
    if "nvh264enc" not in " ".join(c["Container"].get("Environment", [])):
        errs.append("NVENC encoder not configured")
    return errs


class SelkiesLane(unittest.TestCase):
    def setUp(self):
        self.d = tomllib.loads(TOML.read_text())

    def test_valid(self):
        self.assertEqual(check(self.d), [])

    def test_vnc_path_kept(self):
        self.assertTrue(self.d["remote"]["vnc"]["enabled"])
        self.assertEqual(self.d["remote"]["selkies"]["fallback"], "vnc")

    def test_gate_off_by_default(self):
        self.assertFalse(self.d["remote"]["selkies"]["enabled"])

    def test_negative_no_gpu_condition(self):
        d = copy.deepcopy(self.d)
        del d["containers"]["mios-selkies"]["Unit"]["ConditionPathExists"]
        self.assertIn("auto mode needs the unit gated on gpu_device", check(d))

    def test_negative_bad_fallback_and_mode(self):
        d = copy.deepcopy(self.d)
        d["remote"]["selkies"]["fallback"] = "nope"
        d["remote"]["selkies"]["mode"] = "x"
        e = check(d)
        self.assertIn("bad mode", e)
        self.assertIn("fallback is not a declared transport", e)

    def test_negative_missing_section(self):
        d = copy.deepcopy(self.d)
        del d["remote"]["selkies"]
        self.assertTrue(check(d))


if __name__ == "__main__":
    unittest.main()
