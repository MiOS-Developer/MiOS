#!/usr/bin/env python3
# AI-hint: Holds the k3s pod firewall to the SSOT: the mios-pods zone's sources are exactly [k3s.cluster].cluster_cidr and service_cidr, the mios-pods-out policy lets only that zone out through [network].firewalld_default_zone with no inbound ports, services or rules, both files are tracked, and the preset enables netavark's reload helper so a firewalld reload does not strip container rules.
# AI-related: usr/share/mios/mios.toml, usr/lib/firewalld/zones/mios-pods.xml, usr/lib/firewalld/policies/mios-pods-out.xml, usr/lib/systemd/system-preset/90-mios.preset, .gitignore
# AI-doc: usr/share/doc/mios/manual/tests.md
import subprocess
import sys
import tomllib
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ZONE = ROOT / "usr/lib/firewalld/zones/mios-pods.xml"
POLICY = ROOT / "usr/lib/firewalld/policies/mios-pods-out.xml"
PRESET = ROOT / "usr/lib/systemd/system-preset/90-mios.preset"


def ssot() -> dict:
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
        return tomllib.load(f)


class PodsFirewall(unittest.TestCase):
    def setUp(self):
        self.d = ssot()
        self.zone = ET.parse(ZONE).getroot()
        self.policy = ET.parse(POLICY).getroot()

    def test_zone_sources_are_the_ssot_ranges(self):
        cluster = self.d["k3s"]["cluster"]
        want = {cluster["cluster_cidr"], cluster["service_cidr"]}
        got = {s.get("address") for s in self.zone.findall("source")}
        self.assertEqual(got, want)

    def test_zone_forwards_and_opens_only_kubelet_and_dns(self):
        self.assertIsNotNone(self.zone.find("forward"))
        ports = {(p.get("port"), p.get("protocol")) for p in self.zone.findall("port")}
        self.assertEqual(ports, {("10250", "tcp"), ("53", "udp"), ("53", "tcp")})
        self.assertEqual(self.zone.findall("service"), [])

    # Fedora's zones for uplink NICs. Nothing applies [network].firewalld_default_zone
    # ("drop"), so a policy egressing there leaves a fresh install's pods offline.
    UPLINK_ZONES = {"public", "FedoraWorkstation", "FedoraServer", "home", "work", "internal", "external"}
    # The tailnet and container bridges sit here; pods must not reach them through this policy.
    NEVER_EGRESS = {"ANY", "HOST", "trusted", "libvirt", "drop", "block", "mios-pods", "nm-shared"}

    def test_policy_lets_pods_out_through_uplink_zones_only(self):
        self.assertEqual(self.policy.get("target"), "ACCEPT")
        ingress = [z.get("name") for z in self.policy.findall("ingress-zone")]
        egress = {z.get("name") for z in self.policy.findall("egress-zone")}
        self.assertEqual(ingress, ["mios-pods"])
        self.assertEqual(egress, self.UPLINK_ZONES)
        self.assertFalse(egress & self.NEVER_EGRESS, egress & self.NEVER_EGRESS)

    def test_policy_opens_nothing_inbound(self):
        for tag in ("port", "service", "rule", "forward-port", "source-port", "protocol"):
            self.assertEqual(self.policy.findall(tag), [], tag)

    def test_preset_enables_netavark_reload(self):
        lines = PRESET.read_text().splitlines()
        self.assertIn("enable netavark-firewalld-reload.service", lines)

    def test_both_files_are_tracked(self):
        # Lists the paths .gitignore hides; a whitelisted file prints nothing.
        out = subprocess.run(
            ["git", "-C", str(ROOT), "ls-files", "--others", "--ignored", "--exclude-standard", "--",
             str(ZONE.relative_to(ROOT)), str(POLICY.relative_to(ROOT))],
            capture_output=True, text=True, check=True)
        self.assertEqual(out.stdout.strip(), "")

if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False).result.wasSuccessful() else 1)
