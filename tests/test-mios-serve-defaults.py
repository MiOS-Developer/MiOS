#!/usr/bin/python3 -I
# AI-hint: Tests for the vendor serve defaults (operator decision "Enable serve"): [tailscale.serve] is on with the portal, Guacamole and ttyd routes (each still proving its login before it publishes) and one set of route defaults, the node-name RDP routes and svc:rdp stay off because the RDP servers listen on the tailnet themselves, svc:rdp-gnome is on, and a Windows host serves MiOS-DEV's own ports through its tailnet-only portproxy, never `tailscale serve`.
# AI-related: usr/share/mios/mios.toml, mios.toml [tailscale.serve] [tailscale.services] [firewall.windows], usr/libexec/mios/mios-tailscale-sync, Get-MiOS.ps1, build-mios.ps1
from __future__ import annotations

import os
import re
import sys
import tomllib
import unittest

sys.dont_write_bytecode = True
_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.environ.get("MIOS_RDP_TEST_ROOT") or os.path.normpath(os.path.join(_HERE, ".."))
with open(os.path.join(_ROOT, "usr", "share", "mios", "mios.toml"), "rb") as _f:
    SSOT = tomllib.load(_f)


class TestServeDefaults(unittest.TestCase):
    @staticmethod
    def _read(*parts):
        with open(os.path.join(_ROOT, *parts)) as f:
            return f.read()

    def test_serve_is_on_with_web_routes_and_rdp_left_to_the_listeners(self):
        ts = SSOT["tailscale"]
        self.assertIs(ts["serve"]["enabled"], True)
        routes = ts["serve"]["routes"]
        for on in ("portal", "guacamole"):
            self.assertIs(routes[on]["enabled"], True, on)
            self.assertIs(routes[on].get("require_auth"), True, on)  # each still proves its login before it publishes
        for off in ("rdp", "rdp_gnome", "agent_share", "pgvector", "ttyd_bash"):      # the Portal shows the terminal
            self.assertIs(routes[off]["enabled"], False, off)
        self.assertIs(ts["serve"]["reclaim_root"], True)  # the portal takes the root from a hand-made handler
        self.assertEqual(routes["portal"]["path"], "/")
        self.assertIs(ts["services"]["enabled"], True)
        self.assertIs(ts["services"]["rdp-gnome"]["enabled"], True)
        self.assertEqual(ts["services"]["rdp-gnome"]["routes"], ["rdp_gnome"])
        self.assertNotIn("rdp", ts["services"])  # the native server binds tailscale0 only

    def test_route_defaults_are_declared_once(self):
        serve = SSOT["tailscale"]["serve"]
        self.assertEqual(serve["defaults"], {"proto": "https", "path": "/"})
        for name in ("agent_share", "code_server", "forge_http", "portal", "ttyd_bash"):
            self.assertNotIn("proto", serve["routes"][name], name)
        self.assertEqual(serve["routes"]["forge_ssh"]["proto"], "tcp")

    def test_windows_hosts_serve_through_the_portproxy_never_tailscale_serve(self):
        fw = SSOT["firewall"]["windows"]
        for key in ("rdp", "rdp_gnome", "ssh_wsl"):
            self.assertIn(key, fw["expose"])
            self.assertIn(key, fw["tailnet_only"])
        for script in ("Get-MiOS.ps1", "build-mios.ps1"):
            code = [l for l in self._read(script).splitlines() if not l.lstrip().startswith("#")]
            self.assertFalse([l for l in code if re.search(r"tailscale(\.exe)?['\"]?\s+serve", l)], script)

    def test_windows_mesh_inference_lanes_are_tailnet_only(self):
        fw = SSOT["firewall"]["windows"]
        ports = SSOT["ports"]
        self.assertEqual(ports["cpu_node"], 8510)
        self.assertEqual(ports["llm_heavy"], 8520)
        for key in ("cpu_node", "llm_heavy"):
            self.assertIn(key, fw["expose"])
            self.assertIn(key, fw["tailnet_only"])
        for private_key in ("pgvector", "searxng"):
            self.assertNotIn(private_key, fw["expose"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
