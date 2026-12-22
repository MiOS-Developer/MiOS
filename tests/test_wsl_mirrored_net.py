#!/usr/bin/env python3
# AI-hint: Checks usr/lib/udev/rules.d/99-mios-wsl-mirrored-net.rules (reply rules for a WSL2 mirrored interface that appears after boot) and that Windows and Linux give a USB phone network the same route metric.
# AI-related: usr/lib/udev/rules.d/99-mios-wsl-mirrored-net.rules, usr/lib/NetworkManager/conf.d/30-mios-tether-metric.conf, usr/share/mios/mios.toml, build-mios.ps1
import re
import shutil
import subprocess
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RULES = ROOT / "usr/lib/udev/rules.d/99-mios-wsl-mirrored-net.rules"
CONF = ROOT / "usr/lib/NetworkManager/conf.d/30-mios-tether-metric.conf"


class WslMirroredNetTest(unittest.TestCase):
    def test_new_interface_gets_both_reply_rules(self):
        lines = [l for l in RULES.read_text().splitlines() if l and not l.startswith("#")]
        self.assertEqual(len(lines), 1)
        for proto in ("tcp", "udp"):
            self.assertIn(f'RUN+="/usr/sbin/ip rule add pref 0 iif $name ipproto {proto} lookup local"', lines[0])

    def test_only_mirrored_guests_match(self):
        self.assertIn('TEST=="/sys/class/net/loopback0"', RULES.read_text())

    @unittest.skipUnless(shutil.which("udevadm"), "udevadm not installed")
    def test_syntax(self):
        r = subprocess.run(["udevadm", "verify", "--no-style", str(RULES)], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_metric_matches_networkmanager(self):
        metric = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["wsl2"]["tether_route_metric"]
        self.assertEqual({int(m) for m in re.findall(r"^ipv[46]\.route-metric=(\d+)$", CONF.read_text(), re.M)}, {metric})


if __name__ == "__main__":
    unittest.main()
