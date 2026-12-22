#!/usr/bin/env python3
# AI-hint: Unit tests for MiOS VPN Kill-Switch and fwmark split-tunnel manager.
# AI-doc: usr/share/doc/mios/manual/tests.md
import json
import os
import shutil
import subprocess
import tempfile
import unittest

try:
    import tomllib
except ImportError:  # py < 3.11
    import tomli as tomllib  # type: ignore

REPO = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
MIOSD = os.path.join(REPO, "tools", "lib", "miosd.sh")
UNIT = os.path.join(REPO, "usr", "lib", "systemd", "system", "mios-vpn-killswitch.service")
VENDOR = os.path.join(REPO, "usr", "share", "mios", "mios.toml")

class KillSwitchCase(unittest.TestCase):
    """Runs the program with an nft stub that records every call."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-ks-test-")
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.nft_log = os.path.join(self.tmp, "nft.log")
        bindir = os.path.join(self.tmp, "bin")
        os.makedirs(bindir)
        nft = os.path.join(bindir, "nft")
        with open(nft, "w", encoding="utf-8") as fh:
            fh.write(f'#!/bin/sh\necho "$*" >> "{self.nft_log}"\nif [ "$1" = -f ]; then cat > /dev/null; fi\n')
        os.chmod(nft, 0o755)
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith("MIOS_") or k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR")}
        self.env["PATH"] = bindir + os.pathsep + self.env["PATH"]

    def run_tool(self, *args, user_toml=None):
        env = dict(self.env, MIOS_USER_TOML=user_toml) if user_toml else self.env
        res = subprocess.run(["bash", MIOSD, "vpn_killswitch.py", *args], env=env, capture_output=True, text=True)
        if res.returncode == 127:
            self.skipTest(res.stderr.strip())
        return res

    def nft_calls(self):
        if not os.path.exists(self.nft_log):
            return []
        with open(self.nft_log, encoding="utf-8") as fh:
            return fh.read().splitlines()

class TestKillSwitchRuleset(KillSwitchCase):
    def render(self, *args):
        res = self.run_tool("--render-only", "--interface", "wgtest0", *args)
        self.assertEqual(res.returncode, 0, res.stderr)
        return res.stdout

    def test_render_rules_table_and_sets(self):
        rules = self.render("--peer", "198.51.100.1:51820")
        self.assertIn("table inet mios_vpn_guard", rules)
        self.assertIn("set local_ipv4", rules)
        self.assertIn("10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16", rules)
        self.assertIn("set local_ipv6", rules)
        self.assertIn("::1/128", rules)

    def test_render_rules_split_tunnel_fwmark(self):
        rules = self.render()
        self.assertIn("chain output_mangle", rules)
        self.assertIn("meta mark set 0x100 accept", rules)
        self.assertIn("chain output_filter", rules)
        self.assertIn("policy drop;", rules)
        self.assertIn("meta mark 0x100 accept", rules)

    def test_render_rules_dns_and_peer_whitelist(self):
        rules = self.render("--peer", "203.0.113.50:51820")
        self.assertIn("ip daddr 127.0.0.1 udp dport 53 accept", rules)
        self.assertIn("ip daddr 127.0.0.1 tcp dport 53 accept", rules)
        self.assertIn("ip daddr 203.0.113.50 udp dport 51820 accept", rules)

    def test_dry_run_apply_and_flush(self):
        res = self.run_tool("--dry-run", "--interface", "wgtest0")
        self.assertEqual(res.returncode, 0, res.stderr)
        res_apply = json.loads(res.stdout)
        self.assertEqual(res_apply["status"], "dry_run")
        self.assertFalse(res_apply["applied"])

        res = self.run_tool("--dry-run", "--flush")
        self.assertEqual(res.returncode, 0, res.stderr)
        res_flush = json.loads(res.stdout)
        self.assertEqual(res_flush["status"], "dry_run")
        self.assertFalse(res_flush["flushed"])
        self.assertEqual(self.nft_calls(), [])

class TestKillSwitchShippedSSOT(unittest.TestCase):
    """The vendor tier and the unit as shipped."""

    @classmethod
    def setUpClass(cls):
        with open(VENDOR, "rb") as fh:
            cls.vendor = tomllib.load(fh)
        with open(UNIT, encoding="utf-8") as fh:
            cls.unit = fh.read()

    def test_vendor_default_is_false(self):
        vpn = self.vendor["network"]["vpn"]
        self.assertIs(vpn["killswitch"], False)
        self.assertRegex(vpn["interface"], r"^[A-Za-z0-9_.-]{1,15}$")

    def test_operator_tier_may_flip_only_the_toggle(self):
        policy = self.vendor["security"]["operator_tier"]
        self.assertIn("network.vpn.killswitch", policy["toggles"])
        self.assertNotIn("network.vpn.interface", policy["toggles"] + policy["values"])

    def test_unit_gates_on_the_ssot_condition(self):
        directives = [line.strip() for line in self.unit.splitlines() if line.strip() and not line.lstrip().startswith("#")]
        self.assertIn("ExecCondition=/usr/libexec/mios/net/vpn_killswitch.py --condition", directives)
        starts = [d for d in directives if d.startswith("ExecStart=")]
        self.assertEqual(starts, ["ExecStart=/usr/libexec/mios/net/vpn_killswitch.py"])

    def test_no_interface_literal_in_unit(self):
        self.assertNotRegex(self.unit, r"\bwg0\b")

class TestKillSwitchCondition(KillSwitchCase):
    """ExecCondition decisions against temporary vendor / host / operator tiers."""

    @classmethod
    def setUpClass(cls):
        with open(VENDOR, "rb") as fh:
            cls.policy = tomllib.load(fh)["security"]["operator_tier"]

    def setUp(self):
        super().setUp()
        self.vendor = os.path.join(self.tmp, "vendor", "mios.toml")
        self.host = os.path.join(self.tmp, "etc", "mios.toml")
        self.operator = os.path.join(self.tmp, "home", "op", ".config", "mios", "mios.toml")
        for path in (self.vendor, self.host, self.operator):
            os.makedirs(os.path.dirname(path), exist_ok=True)
        self.env.update({
            "MIOS_VENDOR_TOML": self.vendor,
            "MIOS_VENDOR_TOML_D": os.path.join(self.tmp, "vendor", "mios.d"),
            "MIOS_HOST_TOML": self.host,
            "MIOS_HOST_TOML_D": os.path.join(self.tmp, "etc", "mios.d"),
        })

    def write_vendor(self, vpn_block='[network.vpn]\nkillswitch = false\ninterface = "wgtest0"\n'):
        toggles = ", ".join(f'"{t}"' for t in self.policy["toggles"])
        values = ", ".join(f'"{v}"' for v in self.policy["values"])
        with open(self.vendor, "w", encoding="utf-8") as fh:
            fh.write('[identity]\nusername = "op"\n\n[security.operator_tier]\n'
                     f"values = [{values}]\ntoggles = [{toggles}]\n\n[network]\nallow_ssh = true\n\n" + vpn_block)

    def write(self, path, text):
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(text)

    def test_condition_never_touches_the_firewall(self):
        self.write_vendor()
        self.write(self.operator, "[network.vpn]\nkillswitch = true\n")
        self.assertEqual(self.run_tool("--condition", user_toml=self.operator).returncode, 0)
        self.write(self.host, "[network.vpn]\nkillswitch = true\n")
        self.assertEqual(self.run_tool("--condition", user_toml=self.operator).returncode, 0)
        self.assertEqual(self.nft_calls(), [])
        # The stub does see the calls that apply and remove the guard.
        self.assertEqual(self.run_tool().returncode, 0)
        self.assertEqual(self.run_tool("--flush").returncode, 0)
        self.assertEqual(self.nft_calls(), ["-f -", "delete table inet mios_vpn_guard"])

    def test_cli_exit_codes(self):
        self.write_vendor()
        self.assertEqual(self.run_tool("--condition", user_toml=self.operator).returncode, 1)
        self.write(self.operator, "[network.vpn]\nkillswitch = true\n")
        self.assertEqual(self.run_tool("--condition", user_toml=self.operator).returncode, 0)
        self.write(self.operator, '[network.vpn]\nkillswitch = "true"\n')
        self.assertEqual(self.run_tool("--condition", user_toml=self.operator).returncode, 255)

    @unittest.skipUnless(os.geteuid() == 0, "only a system caller looks the operator account up")
    def test_root_reads_the_tier_in_the_operator_accounts_home(self):
        getent = os.path.join(self.tmp, "bin", "getent")
        home = os.path.join(self.tmp, "home", "op")
        self.write(getent, f'#!/bin/sh\n[ "$*" = "passwd -- op" ] && echo "op:x:{os.getuid()}:0::{home}:/bin/sh"\n')
        os.chmod(getent, 0o755)
        self.write_vendor()
        self.assertEqual(self.run_tool("--condition").returncode, 1)
        self.write(self.operator, "[network.vpn]\nkillswitch = true\n")
        self.assertEqual(self.run_tool("--condition").returncode, 0)
        os.remove(getent)
        self.write(getent, "#!/bin/sh\nexit 2\n")
        os.chmod(getent, 0o755)
        self.assertEqual(self.run_tool("--condition").returncode, 255)

    def test_interface_comes_from_the_ssot(self):
        self.write_vendor()
        res = self.run_tool("--render-only")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn('oifname "wgtest0" accept', res.stdout)
        self.write_vendor(vpn_block="")
        res = self.run_tool("--render-only")
        self.assertEqual(res.returncode, 1)
        self.assertNotIn("table inet", res.stdout)

if __name__ == "__main__":
    unittest.main()
