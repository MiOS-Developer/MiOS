#!/usr/bin/env python3
# AI-hint: Checks that the k3s units run mios-k3s-cluster-config before they start and that the marker it writes for an agent switches k3s-agent.service on and the server units off.
# AI-related: usr/libexec/mios/mios-k3s-cluster-config, usr/lib/systemd/system/k3s.service, usr/lib/systemd/system/k3s-agent.service, usr/lib/systemd/system/mios-k3s-cluster-config.service
# AI-functions: TestUnitsWired
"""WHEN a host's [k3s.cluster] names a role THE SYSTEM SHALL start only the k3s unit of that
role, after the projector has written its configuration (ADR-0031)."""

from __future__ import annotations

import os
import subprocess
import tempfile
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", ".."))


class TestUnitsWired(unittest.TestCase):
    def read(self, rel):
        with open(os.path.join(ROOT, rel)) as fh:
            return fh.read()

    def test_host_unit_runs_projector(self):
        self.assertIn(
            "ExecStartPre=/usr/libexec/mios/mios-k3s-cluster-config",
            self.read("usr/lib/systemd/system/k3s.service"),
        )

    def test_container_runs_projector_and_mounts_config(self):
        unit = self.read("usr/share/containers/systemd/mios-k3s.container")
        self.assertIn("ExecStartPre=/usr/libexec/mios/mios-k3s-cluster-config", unit)
        self.assertIn("Volume=/etc/rancher/k3s:/etc/rancher/k3s:z", unit)

    def marker_path(self):
        """The marker an agent's projection leaves, under the default config directory."""
        with tempfile.TemporaryDirectory() as tmp:
            host, token, config = (os.path.join(tmp, name) for name in ("host.toml", "token", "k3s"))
            with open(token, "w") as fh:
                fh.write("shared\n")
            with open(host, "w") as fh:
                fh.write(f'[k3s.cluster]\nrole = "agent"\nserver_url = "https://100.64.0.1:8450"\ntoken_file = "{token}"\n')
            env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_") or k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR")}
            env.update(MIOS_VENDOR_TOML=os.path.join(ROOT, "usr/share/mios/mios.toml"), MIOS_VENDOR_TOML_D="/nonexistent",
                       MIOS_HOST_TOML=host, MIOS_HOST_TOML_D="/nonexistent", MIOS_K3S_CONFIG_DIR=config)
            r = subprocess.run([os.path.join(ROOT, "tools/lib/miosd.sh"), "mios-k3s-cluster-config"],
                               env=env, capture_output=True, text=True)
            if r.returncode == 127:
                self.skipTest(r.stderr.strip())
            self.assertEqual(r.returncode, 0, r.stderr)
            (marker,) = (entry.name for entry in os.scandir(config) if entry.is_file())
        return os.path.join("/etc/rancher/k3s", marker)

    def lines(self, rel):
        return self.read(rel).splitlines()

    def test_agent_unit_runs_k3s_agent_only_on_marker(self):
        unit = self.lines("usr/lib/systemd/system/k3s-agent.service")
        self.assertIn("ExecStart=/usr/bin/k3s agent", unit)
        self.assertIn(f"ConditionPathExists={self.marker_path()}", unit)
        self.assertIn("ExecStartPre=/usr/libexec/mios/mios-k3s-cluster-config", unit)
        self.assertIn("WantedBy=multi-user.target", unit)
        self.assertFalse(any(l.startswith("ExecStart=") and " server" in l for l in unit))

    def test_server_units_off_for_agents(self):
        for rel in ("usr/lib/systemd/system/k3s.service", "usr/share/containers/systemd/mios-k3s.container"):
            with self.subTest(unit=rel):
                self.assertIn(f"ConditionPathExists=!{self.marker_path()}", self.lines(rel))

    def test_agent_marker_written_before_conditions(self):
        # Conditions are checked when the start job runs, after its After= units: the
        # projector oneshot must run first so the marker reflects this boot's role.
        oneshot = self.lines("usr/lib/systemd/system/mios-k3s-cluster-config.service")
        self.assertIn("Type=oneshot", oneshot)
        self.assertIn("ExecStart=/usr/libexec/mios/mios-k3s-cluster-config", oneshot)
        for rel in (
            "usr/lib/systemd/system/k3s-agent.service",
            "usr/lib/systemd/system/k3s.service",
            "usr/share/containers/systemd/mios-k3s.container",
        ):
            with self.subTest(unit=rel):
                unit = self.read(rel)
                for key in ("Wants", "After"):
                    self.assertRegex(unit, rf"(?m)^{key}=.*\bmios-k3s-cluster-config\.service\b")

    def test_agent_unit_enabled_by_preset(self):
        preset = self.lines("usr/lib/systemd/system-preset/90-mios.preset")
        self.assertIn("enable k3s-agent.service", preset)
        self.assertNotIn("disable k3s-agent.service", preset)


if __name__ == "__main__":
    unittest.main()
