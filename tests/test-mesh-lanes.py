#!/usr/bin/env python3
# AI-hint: Every MiOS machine runs mios-mesh-lanes on its timer; which machines and lanes it accepts is tested in the tool's own module.
# AI-related: src/mios-rs/mios-runtime/src/port/mios_mesh_lanes.rs, usr/share/mios/mios.toml [units."mios-mesh-lanes.service"]
"""mios-mesh-lanes is enabled on every machine and its unit starts it."""

import pathlib
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]


class TestMeshLanes(unittest.TestCase):
    def test_it_runs_on_every_machine(self):
        units = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["units"]
        self.assertIn("enable mios-mesh-lanes.timer", (ROOT / "usr/lib/systemd/system-preset/90-mios.preset").read_text().splitlines())
        self.assertEqual(units["mios-mesh-lanes.service"]["Service"]["ExecStart"], "/usr/libexec/mios/mios-mesh-lanes")


if __name__ == "__main__":
    unittest.main()
