#!/usr/bin/python3 -I
# AI-hint: Tests for the tailnet-only service ports and serve defaults (operator decisions): `mios-rdp services-firewall` opens every [firewall].open_ports key as firewalld service mios-services on the tailnet zone or tailnet rich rules (plus the Windows portproxy address on a WSL NAT guest), scrubs every plain opening of those ports from every zone, keeps only AdGuard DNS plain, opens no LAN exception; the unit and SSOT document the console break-glass; the Windows rules are tightened by stable rule Name, never Tailscale-In. Fake firewall-cmd/mios-toml-get only.
# AI-related: usr/libexec/mios/mios-rdp, usr/share/mios/mios.toml, mios.toml [firewall] [firewall.windows], usr/lib/systemd/system/mios-firewall-ports.service, usr/share/doc/mios/manual/ch28-dynamic-network-and-firewall-management.md, tests/test-mios-rdp-gnome.py
from __future__ import annotations

import importlib.machinery
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

sys.dont_write_bytecode = True
_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.environ.get("MIOS_RDP_TEST_ROOT") or os.path.normpath(os.path.join(_HERE, ".."))
_RDP = os.environ.get("MIOS_RDP") or os.path.join(_ROOT, "usr", "libexec", "mios", "mios-rdp")


def _load(path: str, name: str):
    loader = importlib.machinery.SourceFileLoader(name, path)
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


_GNOME = _load(os.path.join(_HERE, "test-mios-rdp-gnome.py"), "mios_rdp_gnome_suite_services")
with open(os.path.join(_ROOT, "usr", "share", "mios", "mios.toml"), "rb") as _f:
    SSOT = tomllib.load(_f)
OPEN = [k for k in SSOT["firewall"]["open_ports"]]
PORTS = {k: SSOT["ports"][k] for k in OPEN}
DNS = SSOT["ports"]["adguard_dns"]
TAILNET_SERVICES = SSOT["firewall"]["tailnet_services"]

FAKE_TOML = r"""#!/usr/bin/env python3
import json, os, sys
if sys.argv[1:2] == ["--section"]:
    print(json.dumps(json.loads(os.environ.get("FAKE_SECTIONS", "{}")).get(sys.argv[2], {})))
else:
    keys = json.loads(os.environ.get("FAKE_KEYS", "{}"))
    print(keys.get(sys.argv[1] + "." + sys.argv[2], sys.argv[-1] if len(sys.argv) > 3 else ""))
"""


class _FwEnv(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-services-fw-test-")
        self.bin = os.path.join(self.tmp, "bin")
        os.mkdir(self.bin)
        _GNOME._bin(self.bin, "firewall-cmd", _GNOME.FAKE_FW)
        _GNOME._bin(self.bin, "mios-toml-get", FAKE_TOML)
        _GNOME._bin(self.bin, "ip", _GNOME.FAKE_IP)
        self.virt("none")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def virt(self, kind, mode="nat"):
        _GNOME._bin(self.bin, "systemd-detect-virt", f"#!/bin/sh\necho {kind}\n[ {kind} != none ]\n")
        _GNOME._bin(self.bin, "wslinfo", f"#!/bin/sh\necho {mode}\n")

    def run_fw(self, zones, iface=None, rdp=None, known=None):
        # firewalld's own service catalogue: every tailnet service unless the test says otherwise
        known = TAILNET_SERVICES + ["mdns", "dhcpv6-client"] if known is None else known
        state = {"default": "public", "iface": {"tailscale0": "FedoraServer"} if iface is None else iface,
                 "services": {k: [] for k in known}, "zones": zones, "log": []}
        sp = os.path.join(self.tmp, "fw.json")
        with open(sp, "w") as f:
            json.dump(state, f)
        keys = {f"ports.{k}": str(v) for k, v in PORTS.items()}
        keys["ports.adguard_dns"] = str(DNS)
        keys["ports.ssh_wsl"] = str(SSOT["ports"]["ssh_wsl"])
        sections = {"firewall": {"open_ports": OPEN, "tailnet_services": TAILNET_SERVICES},
                    "remote.rdp": dict({"enabled": True}, **(rdp or {}))}
        env = {"PATH": self.bin + ":/usr/bin:/bin", "MIOS_TOML_GET": os.path.join(self.bin, "mios-toml-get"),
               "FAKE_KEYS": json.dumps(keys), "FAKE_SECTIONS": json.dumps(sections), "FAKE_FW_STATE": sp,
               "HOME": self.tmp, "LANG": "C"}
        r = subprocess.run(["bash", _RDP, "services-firewall"], capture_output=True, text=True, timeout=120, env=env)
        self.assertEqual(r.returncode, 0, r.stderr)
        with open(sp) as f:
            return json.load(f), r.stderr

    @staticmethod
    def _z(ports=(), services=(), rich=()):
        return {"ports": list(ports), "services": list(services), "rich": list(rich)}


class TestServicesFirewall(_FwEnv):
    def test_native_tensor_worker_is_tailnet_only_and_coordinator_stays_local(self):
        self.assertIn("rpc_igpu", OPEN)
        self.assertNotIn("llm_distributed", OPEN)
        rpc = "%d/tcp" % SSOT["ports"]["rpc_igpu"]
        coordinator = "%d/tcp" % SSOT["ports"]["llm_distributed"]
        st, _ = self.run_fw({"public": self._z(ports=[rpc]), "FedoraServer": self._z()})
        self.assertIn(rpc, st["services"]["mios-services"])
        self.assertNotIn(coordinator, st["services"]["mios-services"])
        self.assertIn("mios-services", st["zones"]["FedoraServer"]["services"])
        self.assertNotIn("mios-services", st["zones"]["public"]["services"])
        self.assertNotIn(rpc, st["zones"]["public"]["ports"])

    def test_every_open_port_is_tailnet_only_and_plain_openings_are_scrubbed(self):
        plain = ["%d/tcp" % PORTS[k] for k in ("ssh", "cockpit", "open_webui", "guacamole_web")] + ["22/tcp"]
        st, err = self.run_fw({"public": self._z(ports=plain), "FedoraServer": self._z(), "trusted": self._z()})
        self.assertEqual(sorted(st["services"]["mios-services"]), sorted({"%d/tcp" % p for p in PORTS.values()}))
        self.assertIn("mios-services", st["zones"]["FedoraServer"]["services"])
        self.assertNotIn("mios-services", st["zones"]["public"]["services"])
        for z in st["zones"].values():
            for p in PORTS.values():
                self.assertNotIn("%d/tcp" % p, z["ports"], "a plain service port survived")
        self.assertIn("22/tcp", st["zones"]["public"]["ports"])  # not ours: left alone
        self.assertIn("removed plain %d/tcp from zone public" % PORTS["ssh"], err)

    def test_a_port_inside_a_plain_range_is_scrubbed_too(self):
        p = PORTS["ssh"]
        sp = os.path.join(self.tmp, "calls")
        with open(os.path.join(self.bin, "firewall-cmd")) as f:
            fake = f.read()
        head, rest = fake.split("\n", 1)
        _GNOME._bin(self.bin, "firewall-cmd", head + "\nimport sys\nopen(%r, 'a').write(' '.join(sys.argv[1:]) + '\\n')\n" % sp + rest)
        self.run_fw({"public": self._z(ports=["%d-%d/tcp" % (p - 1, p + 1), "%d/udp" % PORTS["cockpit"]]),
                     "FedoraServer": self._z()})
        with open(sp) as f:
            removed = [line for line in f.read().splitlines() if "--zone=public --remove-port=" in line]
        self.assertTrue(any(line.endswith("--remove-port=%d/tcp" % p) for line in removed), removed)
        self.assertFalse(any("--remove-port=%d/" % PORTS["cockpit"] in line for line in removed), removed)

    def test_no_firewall_call_per_port_and_zone(self):
        # every firewall-cmd starts Python; one per port and zone kept the Portal down for minutes at each boot
        sp = os.path.join(self.tmp, "calls")
        with open(os.path.join(self.bin, "firewall-cmd")) as f:
            head, rest = f.read().split("\n", 1)
        _GNOME._bin(self.bin, "firewall-cmd", head + "\nopen(%r, 'a').write('x')\n" % sp + rest)
        def calls(n):
            if os.path.exists(sp):
                os.unlink(sp)
            zones = {"public": self._z(), "FedoraServer": self._z()}
            zones.update(("z%d" % i, self._z()) for i in range(n))
            self.run_fw(zones)
            return os.path.getsize(sp)
        few, many = calls(0), calls(6)
        self.assertLessEqual(many - few, 6 * 3)

    def test_dns_alone_stays_plain_for_the_blades_lan_clients(self):
        st, _ = self.run_fw({"public": self._z(), "FedoraServer": self._z()})
        log = [a for a in st["log"] if any(x.startswith("--add-port=") for x in a) and not any(x.startswith("--zone=") or x.startswith("--service=") for x in a)]
        self.assertEqual(sorted(x for a in log for x in a if x.startswith("--add-port=")),
                         sorted(["--add-port=%d/tcp" % DNS, "--add-port=%d/udp" % DNS]))

    def test_unzoned_tailnet_uses_cidr_rich_rules_never_a_lan_source(self):
        st, _ = self.run_fw({"public": self._z()}, iface={}, rdp={"allow_lan": True, "lan_cidrs": ["192.168.0.0/16"]})
        rich = st["zones"]["public"]["rich"]
        self.assertIn('rule family="ipv4" source address="100.64.0.0/10" service name="mios-services" accept', rich)
        self.assertIn('rule family="ipv6" source address="fd7a:115c:a1e0::/48" service name="mios-services" accept', rich)
        self.assertFalse([r for r in rich if "192.168." in r], "allow_lan widened the service ports")

    def test_wsl_nat_guest_admits_the_windows_portproxy_address(self):
        self.virt("wsl", "nat")
        st, err = self.run_fw({"public": self._z()}, iface={})
        self.assertIn('rule family="ipv4" source address="172.25.112.1/32" service name="mios-services" accept',
                      st["zones"]["public"]["rich"])
        # The sshd port its Windows host forwards joins the service there, and only there.
        self.assertIn("%d/tcp" % SSOT["ports"]["ssh_wsl"], st["services"]["mios-services"])

    def test_bare_metal_does_not_open_the_wsl_sshd_forward(self):
        st, _ = self.run_fw({"public": self._z(), "FedoraServer": self._z()})
        self.assertNotIn("%d/tcp" % SSOT["ports"]["ssh_wsl"], st["services"]["mios-services"])

    def test_tailnet_off_opens_nothing(self):
        st, err = self.run_fw({"public": self._z(), "FedoraServer": self._z()}, rdp={"allow_tailscale": False})
        for z in st["zones"].values():
            self.assertNotIn("mios-services", z["services"])
            self.assertFalse([r for r in z["rich"] if "mios-services" in r])
        self.assertIn("closed everywhere", err)


class TestTailnetServices(_FwEnv):
    def test_ssh_shares_and_hci_lanes_move_to_the_tailnet_zone(self):
        lan = ["ssh", "samba", "nfs", "high-availability", "kubelet", "mdns", "dhcpv6-client"]
        st, err = self.run_fw({"public": self._z(services=lan), "FedoraServer": self._z(), "libvirt": self._z(services=["cockpit"])})
        for s in TAILNET_SERVICES:
            self.assertIn(s, st["zones"]["FedoraServer"]["services"], s)
            self.assertNotIn(s, st["zones"]["public"]["services"], s)
        self.assertNotIn("cockpit", st["zones"]["libvirt"]["services"])
        self.assertEqual(sorted(st["zones"]["public"]["services"]), ["dhcpv6-client", "mdns"])  # LAN-only by design
        self.assertIn("%d firewalld services" % len(TAILNET_SERVICES), err)

    def test_unzoned_tailnet_gets_rich_rules_per_service(self):
        st, _ = self.run_fw({"public": self._z(services=["ssh", "samba"])}, iface={})
        rich = st["zones"]["public"]["rich"]
        for s in ("ssh", "samba", "high-availability", "kubelet"):
            self.assertIn('rule family="ipv4" source address="100.64.0.0/10" service name="%s" accept' % s, rich)
        self.assertNotIn("ssh", st["zones"]["public"]["services"])
        self.assertNotIn("samba", st["zones"]["public"]["services"])

    def test_stale_service_rules_are_replaced_not_stacked(self):
        old = 'rule family="ipv4" source address="192.168.0.0/16" service name="samba" accept'
        st, _ = self.run_fw({"public": self._z(rich=[old])}, iface={})
        self.assertNotIn(old, st["zones"]["public"]["rich"])
        self.assertEqual(1, st["zones"]["public"]["rich"].count(
            'rule family="ipv4" source address="100.64.0.0/10" service name="samba" accept'))

    def test_a_service_firewalld_lacks_is_skipped(self):
        st, err = self.run_fw({"public": self._z(), "FedoraServer": self._z()}, known=["ssh"])
        self.assertEqual(st["zones"]["FedoraServer"]["services"].count("ssh"), 1)
        self.assertNotIn("kubelet", st["zones"]["FedoraServer"]["services"])
        self.assertIn("firewalld has no service 'kubelet'", err)

    def test_ssot_lists_the_hci_lanes(self):
        for s in ("ssh", "samba", "nfs", "high-availability", "kubelet"):
            self.assertIn(s, TAILNET_SERVICES)
        for lan in ("mdns", "dhcpv6-client", "mios-pxe"):
            self.assertNotIn(lan, TAILNET_SERVICES)


class TestTailnetOnlySurfaces(unittest.TestCase):
    @staticmethod
    def _read(*parts):
        with open(os.path.join(_ROOT, *parts)) as f:
            return f.read()

    def test_unit_runs_the_tailnet_opening_and_documents_break_glass(self):
        unit = self._read("usr", "lib", "systemd", "system", "mios-firewall-ports.service")
        self.assertIn("ExecStart=/usr/libexec/mios/mios-rdp services-firewall", unit)
        self.assertNotIn("--add-port=$", unit)  # the old plain opening loop is gone
        self.assertIn("NanoKVM", unit)
        manual = self._read("usr", "share", "doc", "mios", "manual", "ch28-dynamic-network-and-firewall-management.md")
        self.assertIn("Break-glass", manual)
        self.assertIn("mios-services", manual)
        toml = self._read("usr", "share", "mios", "mios.toml")
        head = toml[toml.index("# [firewall] -- "):toml.index("\n[firewall]\n")]
        self.assertIn("TAILNET ONLY", head)
        self.assertIn("NanoKVM", head)

    def test_the_lan_ssh_switch_opens_nothing(self):
        # [network].allow_ssh has no firewall consumer, so it cannot become a LAN SSH exception.
        rdp = self._read("usr", "libexec", "mios", "mios-rdp")
        self.assertNotIn("allow_ssh", rdp)
        self.assertNotIn("ALLOW_SSH", self._read("usr", "lib", "systemd", "system", "mios-firewall-ports.service"))

    def test_windows_tightening_is_by_rule_name_and_never_tailscale_in(self):
        fw = SSOT["firewall"]["windows"]
        self.assertEqual(fw["scope_rules"], ["RemoteDesktop-UserMode-In-TCP", "RemoteDesktop-UserMode-In-UDP"])
        self.assertEqual(fw["disable_rules"], ["RemoteDesktop-Shadow-In-TCP", "MiOS-WSL-SSH"])
        self.assertTrue(fw["rollback_file"].lower().startswith("c:\\programdata\\mios\\"))
        for names in (fw["scope_rules"], fw["disable_rules"]):
            self.assertNotIn("Tailscale-In", names)
        self.assertEqual(SSOT["ports"]["ssh_wsl"], 22)


if __name__ == "__main__":
    unittest.main(verbosity=2)
