#!/usr/bin/env python3
# AI-hint: Checks the announcement and WireGuard file that the mesh command writes (task_532 / task_2765).
# AI-related: usr/libexec/mios/net/mdns_mesh.py
"""Command-line tests for mdns_mesh.py; peers, configuration text and arguments are tested in the Rust module."""

import json
import subprocess
import tempfile
import unittest
from pathlib import Path

_MIOSD = Path(__file__).resolve().parents[1] / "tools/lib/miosd.sh"


class TestMDNSMesh(unittest.TestCase):
    def run_tool(self, *args):
        done = subprocess.run([_MIOSD, "mdns_mesh.py", *args, "--mock", "--json"], capture_output=True, text=True)
        if done.returncode == 127:
            self.skipTest("no miosd: cd src/mios-rs && cargo build -p miosd")
        self.assertEqual(done.returncode, 0, done.stderr)
        return json.loads(done.stdout)

    def test_local_announcement_format(self):
        rec = self.run_tool("--announce", "--node-id", "test-blade-01")["record"]
        self.assertEqual(rec["node_id"], "test-blade-01")
        self.assertEqual(rec["service"], "_mios-mesh._udp.local.")
        self.assertEqual(rec["port"], 51820)
        self.assertIn("mock_wg_pubkey", rec["wg_pubkey"])

    def test_cli_execution_render_config_mock(self):
        with tempfile.TemporaryDirectory(prefix="mios-test-mdnsmesh-") as tmp:
            out_path = Path(tmp) / "cli_wg0.conf"
            shown = self.run_tool("--render-config", "--output", str(out_path))
            self.assertEqual(out_path.read_text(), shown["config"])
        for line in ("[Interface]", "ListenPort = 51820", "[Peer]",
                     "AllowedIPs = 10.42.0.2/32", "AllowedIPs = 10.42.0.3/32"):
            self.assertIn(line, shown["config"])


if __name__ == "__main__":
    unittest.main()
