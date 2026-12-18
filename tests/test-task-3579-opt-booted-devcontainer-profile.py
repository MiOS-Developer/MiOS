#!/usr/bin/env python3
"""Task 3579: opt-in booted devcontainer profile (systemd PID 1)."""
import json, subprocess, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def load():
    t = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
    return t["devcontainer"]["booted"]


def gate(cmd, state):
    """Run a lifecycle command with a stub systemctl printing `state`."""
    import tempfile, os
    with tempfile.TemporaryDirectory() as d:
        s = Path(d) / "systemctl"
        s.write_text(f"#!/bin/sh\necho {state}\n[ {state} = running ]\n")
        s.chmod(0o755)
        env = dict(os.environ, PATH=f"{d}:{os.environ['PATH']}")
        return subprocess.run(["sh", "-c", cmd], env=env, capture_output=True).returncode


class Booted(unittest.TestCase):
    def setUp(self):
        self.cfg = load()
        self.dc = json.loads((ROOT / self.cfg["config"]).read_text())

    def test_privileged_init(self):
        self.assertTrue(self.cfg["privileged"])
        self.assertTrue(self.dc["privileged"])
        self.assertIs(self.dc["overrideCommand"], False)
        args = self.dc["runArgs"]
        self.assertEqual(args[args.index("--entrypoint") + 1], self.cfg["init_command"])

    def test_lifecycle_gated(self):
        for k in ("postCreateCommand", "postStartCommand"):
            self.assertIn(self.cfg["ready_command"], self.dc[k])
            self.assertEqual(gate(self.dc[k], "running"), 0)
            self.assertEqual(gate(self.dc[k], "degraded"), 0)
            self.assertNotEqual(gate(self.dc[k], "offline"), 0)  # negative
            self.assertNotEqual(gate(self.dc[k], "stopping"), 0)  # negative

    def test_default_profile_unchanged(self):
        d = json.loads((ROOT / self.cfg["default_config"]).read_text())
        self.assertNotIn("privileged", d)
        self.assertNotIn("overrideCommand", d)
        self.assertNotIn("--entrypoint", d.get("runArgs", []))
        self.assertNotEqual(self.cfg["config"], self.cfg["default_config"])


if __name__ == "__main__":
    unittest.main()
