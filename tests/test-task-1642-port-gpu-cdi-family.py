#!/usr/bin/env python3
"""task_1642: GPU CDI family (23/25/26/27) ported to `miosd render-cdi`.

Positive: miosd has a render-cdi subcommand with a golden fixture, and each
phase script is a shim that defers to it behind the MIOS_NATIVE toggle.
Negative: the shim check must reject a script that has no toggle, and a
script that still hand-emits CDI YAML / calls nvidia-ctk itself.
"""
import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
PHASES = ["23-gpu-passthrough", "25-gpu-cdi-toolkits",
          "26-nvidia-cdi-refresh", "27-vm-gating"]
MIOSD = ROOT / "src/mios-rs/miosd/src"


def is_shim(text: str) -> bool:
    return ("MIOS_NATIVE" in text and "render-cdi" in text
            and "nvidia-ctk" not in text and "cdiVersion" not in text)


class RenderCdi(unittest.TestCase):
    def test_miosd_has_render_cdi(self):
        hits = [p for p in MIOSD.rglob("*.rs") if "render-cdi" in p.read_text()
                or "render_cdi" in p.name]
        self.assertTrue(hits, "miosd has no render-cdi subcommand")

    def test_golden_fixture_present(self):
        fx = list(ROOT.glob("src/mios-rs/miosd/tests/fixtures/cdi/*.yaml"))
        self.assertTrue(fx, "no golden CDI fixture")
        self.assertTrue((ROOT / "src/mios-rs/miosd/tests/render_cdi.rs").is_file())

    def test_ssot_drives_render(self):
        import tomllib
        t = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        rc = t["gpu"]["render_cdi"]
        for vendor, spec in t["gpu"]["cdi"].items():
            if "device" not in spec:  # shared sub-tables such as [gpu.cdi.scope]
                continue
            self.assertIn(vendor, rc, f"[gpu.render_cdi.{vendor}] missing")
            self.assertTrue(rc[vendor]["device_nodes"])
        self.assertIn("hv_sock", rc["vm_gating"]["modules"])
        self.assertTrue(rc["refresh"]["required_units"])

    def test_phases_are_shims(self):
        for ph in PHASES:
            text = (ROOT / "automation" / f"{ph}.sh").read_text()
            self.assertTrue(is_shim(text), f"{ph}.sh is not a MIOS_NATIVE shim")

    def test_negative_controls(self):
        self.assertFalse(is_shim("#!/bin/bash\necho hi\n"))
        self.assertFalse(is_shim("MIOS_NATIVE render-cdi\nnvidia-ctk cdi generate\n"))
        self.assertFalse(is_shim("MIOS_NATIVE render-cdi\ncdiVersion: 0.5.0\n"))
        self.assertTrue(is_shim("[ -n \"$MIOS_NATIVE\" ] && exec miosd render-cdi\n"))


if __name__ == "__main__":
    unittest.main()
