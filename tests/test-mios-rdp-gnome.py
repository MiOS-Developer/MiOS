#!/usr/bin/python3 -I
# AI-hint: Tests for GNOME remote login over RDP ([remote.gnome], usr/libexec/mios/mios-rdp gnome | enabled gnome | firewall): the firewall opens [ports].rdp_gnome only on the tailnet zone, adds the Windows host's portproxy address on a WSL NAT guest (never in mirrored mode or when allow_wsl_host is off) and scrubs stale openings; the gate fails open with a message naming the secrets.env keys when credentials are unset, refuses a group/world-readable secrets file and non-root callers; provisioning hands the password to grdctl on stdin only (never argv or logs), generates the host TLS cert at runtime, pins the SSOT port and starts GDM + the daemon. Fake firewall-cmd/grdctl/systemctl/id/ip only: no real firewalld, GDM or GRD.
# AI-related: usr/libexec/mios/mios-rdp, usr/share/mios/mios.toml, mios.toml [remote.gnome] [remote.rdp] [ports].rdp_gnome, usr/lib/systemd/system/mios-rdp-gnome.service, usr/lib/systemd/system/gnome-remote-desktop.service.d/20-mios.conf, tests/test-mios-rdp-bridge.py
from __future__ import annotations

import importlib.machinery
import importlib.util
import json
import os
import pwd
import re
import shutil
import stat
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


# The fake firewall-cmd and the helper that writes fake binaries are the bridge suite's own.
_BRIDGE_SUITE = _load(os.path.join(_HERE, "test-mios-rdp-bridge.py"), "mios_rdp_bridge_suite")
FAKE_FW = _BRIDGE_SUITE.FAKE_FW
_bin = _BRIDGE_SUITE._bin

FAKE_TOML = r"""#!/usr/bin/env python3
import json, os, sys
sections = json.loads(os.environ.get("FAKE_SECTIONS", "{}"))
if sys.argv[1:2] == ["--section"]:
    print(json.dumps(sections.get(sys.argv[2], {})))
else:
    print(sys.argv[-1])
"""

# Records every call; set-credentials also records what arrived on stdin.
FAKE_GRDCTL = r"""#!/usr/bin/env python3
import json, os, sys
log = os.environ["FAKE_LOG"]
entry = {"tool": "grdctl", "argv": sys.argv[1:]}
if "set-credentials" in sys.argv:
    sys.stdout.write("Password: ")
    entry["stdin"] = sys.stdin.readline()
with open(log, "a") as f:
    f.write(json.dumps(entry) + "\n")
sys.exit(int(os.environ.get("FAKE_GRDCTL_RC", "0")))
"""

FAKE_SYSTEMCTL = r"""#!/usr/bin/env python3
import json, os, sys
with open(os.environ["FAKE_LOG"], "a") as f:
    f.write(json.dumps({"tool": "systemctl", "argv": sys.argv[1:]}) + "\n")
"""

FAKE_ID = """#!/bin/sh
if [ "$1" = "-u" ] && [ $# -eq 1 ]; then echo "${FAKE_UID:-0}"; exit 0; fi
exec /usr/bin/id "$@"
"""

FAKE_IP = """#!/bin/sh
echo "default via ${FAKE_GW:-172.25.112.1} dev eth0 proto kernel onlink"
"""

ME = pwd.getpwuid(os.getuid()).pw_name
USER_KEY, PASS_KEY = "MIOS_RDP_GNOME_USER", "MIOS_RDP_GNOME_PASSWORD"
SECRET = "s3cret-Value_42"


class _GnomeEnv(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-rdp-gnome-test-")
        self.bin = os.path.join(self.tmp, "bin")
        os.mkdir(self.bin)
        self.log = os.path.join(self.tmp, "calls.jsonl")
        open(self.log, "w").close()
        for name, body in (("firewall-cmd", FAKE_FW), ("mios-toml-get", FAKE_TOML), ("grdctl", FAKE_GRDCTL),
                           ("systemctl", FAKE_SYSTEMCTL), ("id", FAKE_ID), ("ip", FAKE_IP)):
            _bin(self.bin, name, body)
        self.virt("none")
        self.daemon = os.path.join(self.tmp, "gnome-remote-desktop-daemon")
        _bin(self.tmp, "gnome-remote-desktop-daemon", "#!/bin/sh\nexit 0\n")
        self.secrets = os.path.join(self.tmp, "secrets.env")
        self.state_dir = os.path.join(self.tmp, "grd-tls")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def virt(self, kind: str, wsl_mode: str = "nat"):
        _bin(self.bin, "systemd-detect-virt", f"#!/bin/sh\necho {kind}\n[ {kind} != none ]\n")
        _bin(self.bin, "wslinfo", f"#!/bin/sh\necho {wsl_mode}\n")

    def write_secrets(self, body: str, mode: int = 0o600):
        with open(self.secrets, "w") as f:
            f.write(body)
        os.chmod(self.secrets, mode)

    def sections(self, gnome=None, rdp=None):
        g = {"enabled": True, "credentials_file": self.secrets, "state_dir": self.state_dir, "grd_user": ME,
             "username_key": USER_KEY, "password_key": PASS_KEY}
        g.update(gnome or {})
        r = {"enabled": True}
        r.update(rdp or {})
        return {"remote.gnome": g, "remote.rdp": r}

    def run_rdp(self, *args, sections=None, **extra):
        env = {"PATH": self.bin + ":/usr/bin:/bin", "MIOS_TOML_GET": os.path.join(self.bin, "mios-toml-get"),
               "MIOS_PORTS_RDP": "8300", "MIOS_PORTS_RDP_GNOME": "8340", "MIOS_GRD_DAEMON": self.daemon,
               "MIOS_GRDCTL": os.path.join(self.bin, "grdctl"), "FAKE_LOG": self.log,
               "FAKE_SECTIONS": json.dumps(sections or self.sections()), "HOME": self.tmp, "LANG": "C"}
        env.update(extra)
        return subprocess.run(["bash", _RDP, *args], capture_output=True, text=True, timeout=120, env=env)

    def calls(self, tool: str):
        with open(self.log) as f:
            return [json.loads(l) for l in f if l.strip() and json.loads(l)["tool"] == tool]


class TestGnomeFirewall(_GnomeEnv):
    RICH_TS = 'rule family="ipv4" source address="100.64.0.0/10" service name="mios-rdp-gnome" accept'

    @staticmethod
    def _z(ports=(), services=(), rich=()):
        return {"ports": list(ports), "services": list(services), "rich": list(rich)}

    def _fw(self, zones, iface=None, sections=None):
        state = {"default": "public", "iface": iface if iface is not None else {"tailscale0": "FedoraServer"},
                 "services": {"ssh": []}, "zones": zones, "log": []}
        sp = os.path.join(self.tmp, "fw.json")
        with open(sp, "w") as f:
            json.dump(state, f)
        r = self.run_rdp("firewall", sections=sections, FAKE_FW_STATE=sp)
        self.assertEqual(r.returncode, 0, r.stderr)
        with open(sp) as f:
            return json.load(f), r.stderr

    def test_positive_gnome_service_on_the_tailnet_zone_only(self):
        st, err = self._fw({"public": self._z(services=["ssh"]), "FedoraServer": self._z()})
        self.assertEqual(st["services"]["mios-rdp-gnome"], ["8340/tcp"])
        self.assertEqual(st["services"]["mios-rdp"], ["8300/tcp"])
        self.assertIn("mios-rdp-gnome", st["zones"]["FedoraServer"]["services"])
        self.assertNotIn("mios-rdp-gnome", st["zones"]["public"]["services"])
        self.assertEqual(st["zones"]["public"]["rich"], [])
        self.assertIn("GNOME RDP 8340/tcp open on: zone FedoraServer", err)

    def test_positive_unzoned_tailnet_gets_cidr_rich_rules_never_a_plain_port(self):
        st, _ = self._fw({"public": self._z()}, iface={})
        self.assertIn(self.RICH_TS, st["zones"]["public"]["rich"])
        self.assertNotIn("8340/tcp", st["zones"]["public"]["ports"])
        self.assertNotIn("mios-rdp-gnome", st["zones"]["public"]["services"])

    def test_negative_no_daemon_closes_and_scrubs(self):
        os.remove(self.daemon)
        st, err = self._fw({"public": self._z(ports=["8340/tcp", "22/tcp"], services=["mios-rdp-gnome"],
                                              rich=[self.RICH_TS]),
                            "FedoraServer": self._z(services=["mios-rdp-gnome"])})
        for z in st["zones"].values():
            self.assertNotIn("mios-rdp-gnome", z["services"])
            self.assertNotIn("8340/tcp", z["ports"])
            self.assertNotIn(self.RICH_TS, z["rich"])
        self.assertEqual(st["zones"]["public"]["ports"], ["22/tcp"])  # unrelated opening kept
        self.assertIn("GNOME RDP 8340/tcp closed everywhere", err)

    def test_negative_disabled_gnome_closes_while_rdp_stays(self):
        st, err = self._fw({"public": self._z(), "FedoraServer": self._z(services=["mios-rdp-gnome"])},
                           sections=self.sections(gnome={"enabled": False}))
        self.assertNotIn("mios-rdp-gnome", st["zones"]["FedoraServer"]["services"])
        self.assertIn("mios-rdp", st["zones"]["FedoraServer"]["services"])
        self.assertIn("closed everywhere (enabled=false", err)

    def test_positive_wsl_gnome_owning_rdp_opens_only_mios_rdp_gnome(self):
        self.virt("wsl", "nat")
        st, err = self._fw({"public": self._z()}, iface={}, sections=self.sections(gnome={"wsl_port_key": "rdp"}))
        rich = st["zones"]["public"]["rich"]
        self.assertIn('rule family="ipv4" source address="172.25.112.1/32" service name="mios-rdp-gnome" accept', rich)
        # On a WSL guest GNOME remote login owns [ports].rdp (the forwarded port); mios-rdp is not opened beside it.
        self.assertEqual(st["services"]["mios-rdp-gnome"], ["8300/tcp"])
        self.assertFalse([r for r in rich if 'service name="mios-rdp"' in r])
        self.assertNotIn("8300/tcp", st["zones"]["public"]["ports"])
        self.assertIn("from the WSL host 172.25.112.1/32", err)
        self.assertIn("is GNOME remote login's on this host", err)

    def test_positive_wsl_nat_accepts_the_windows_portproxy_address_only(self):
        self.virt("wsl", "nat")
        st, err = self._fw({"public": self._z()}, iface={})
        self.assertIn("from the WSL host 172.25.112.1/32", err)
        self.assertNotIn("8300/tcp", st["zones"]["public"]["ports"])
        self.assertNotIn("8340/tcp", st["zones"]["public"]["ports"])
        self.assertEqual(st["services"]["mios-rdp-gnome"], ["8340/tcp"])
        rich = st["zones"]["public"]["rich"]
        for s in ("mios-rdp", "mios-rdp-gnome"):
            self.assertIn(f'rule family="ipv4" source address="172.25.112.1/32" service name="{s}" accept', rich)

    def test_negative_wsl_mirrored_and_switch_off_add_no_host_rule(self):
        for kind, mode, rdp in (("wsl", "mirrored", {}), ("wsl", "nat", {"allow_wsl_host": False}),
                                ("kvm", "nat", {})):
            with self.subTest(kind=kind, mode=mode, rdp=rdp):
                self.virt(kind, mode)
                st, _ = self._fw({"public": self._z()}, iface={}, sections=self.sections(rdp=rdp))
                self.assertFalse([r for r in st["zones"]["public"]["rich"] if "172.25.112.1" in r])

    def test_negative_bad_gateway_is_never_turned_into_a_rule(self):
        self.virt("wsl", "nat")
        state = {"default": "public", "iface": {}, "services": {}, "zones": {"public": self._z()}, "log": []}
        sp = os.path.join(self.tmp, "fw.json")
        with open(sp, "w") as f:
            json.dump(state, f)
        r = self.run_rdp("firewall", FAKE_FW_STATE=sp, FAKE_GW="0.0.0.0/0;evil")
        self.assertEqual(r.returncode, 0, r.stderr)
        with open(sp) as f:
            rich = json.load(f)["zones"]["public"]["rich"]
        self.assertFalse([x for x in rich if "evil" in x or "0.0.0.0" in x])


class TestGnomeGate(_GnomeEnv):
    def test_positive_ready_with_both_keys(self):
        self.write_secrets(f"OTHER=x\n{USER_KEY}=rdpuser\n{PASS_KEY}={SECRET}\n")
        r = self.run_rdp("enabled", "gnome")
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_negative_unset_credentials_fail_open_with_the_key_names(self):
        for body in ("", f"{USER_KEY}=rdpuser\n", f"{USER_KEY}=rdpuser\n{PASS_KEY}=\n"):
            with self.subTest(body=body):
                self.write_secrets(body)
                r = self.run_rdp("enabled", "gnome")
                self.assertEqual(r.returncode, 1)
                self.assertIn(USER_KEY, r.stderr)
                self.assertIn(PASS_KEY, r.stderr)
                self.assertIn(self.secrets, r.stderr)

    def test_negative_missing_file_fails_open(self):
        r = self.run_rdp("enabled", "gnome")
        self.assertEqual(r.returncode, 1)
        self.assertIn("stays off", r.stderr)

    def test_negative_group_readable_secrets_refused_without_leaking(self):
        self.write_secrets(f"{USER_KEY}=rdpuser\n{PASS_KEY}={SECRET}\n", mode=0o640)
        r = self.run_rdp("enabled", "gnome")
        self.assertEqual(r.returncode, 1)
        self.assertIn("readable by group or others", r.stderr)
        self.assertNotIn(SECRET, r.stderr + r.stdout)

    def test_negative_non_root_and_disabled_and_no_daemon(self):
        self.write_secrets(f"{USER_KEY}=rdpuser\n{PASS_KEY}={SECRET}\n")
        self.assertEqual(self.run_rdp("enabled", "gnome", FAKE_UID="1000").returncode, 1)
        self.assertEqual(self.run_rdp("enabled", "gnome", sections=self.sections(gnome={"enabled": False})).returncode, 1)
        os.remove(self.daemon)
        r = self.run_rdp("enabled", "gnome")
        self.assertEqual(r.returncode, 1)
        self.assertIn("not installed", r.stderr)

    def test_gnome_gate_is_independent_of_remote_rdp_enabled(self):
        self.write_secrets(f"{USER_KEY}=rdpuser\n{PASS_KEY}={SECRET}\n")
        r = self.run_rdp("enabled", "gnome", sections=self.sections(rdp={"enabled": False}))
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_secret_parsing_is_bare_and_never_sourced(self):
        marker = os.path.join(self.tmp, "pwned")
        body = (f"{PASS_KEY}=first\r\n# {PASS_KEY}=comment\nX{PASS_KEY}=prefix\n"
                f"{PASS_KEY}=$(touch {marker})last\n")
        self.write_secrets(body)
        with open(_RDP) as f:
            fn = re.search(r"^_secret_value\(\) \{.*?^\}\n", f.read(), re.S | re.M).group(0)
        r = subprocess.run(["bash", "-c", "set -euo pipefail\n" + fn + '_secret_value "$1" "$2"', "t",
                            self.secrets, PASS_KEY], capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout, f"$(touch {marker})last")  # last assignment, verbatim, not executed
        self.assertFalse(os.path.exists(marker))


class TestGnomeProvision(_GnomeEnv):
    def test_positive_provisions_the_daemon_from_ssot_and_secrets(self):
        self.write_secrets(f"{USER_KEY}=rdpuser\n{PASS_KEY}={SECRET}\n")
        r = self.run_rdp("gnome")
        self.assertEqual(r.returncode, 0, r.stderr)
        g = self.calls("grdctl")
        argvs = [c["argv"] for c in g]
        self.assertIn(["--system", "rdp", "set-port", "8340"], argvs)
        self.assertIn(["--system", "rdp", "disable-port-negotiation"], argvs)
        self.assertIn(["--system", "rdp", "set-tls-cert", os.path.join(self.state_dir, "cert.pem")], argvs)
        self.assertIn(["--system", "rdp", "set-tls-key", os.path.join(self.state_dir, "key.pem")], argvs)
        self.assertIn(["--system", "rdp", "set-credentials", "rdpuser"], argvs)
        self.assertEqual(argvs[-1], ["--system", "rdp", "enable"])
        creds = [c for c in g if "set-credentials" in c["argv"]]
        self.assertEqual(creds[0]["stdin"], SECRET + "\n")  # the password arrives on stdin only
        self.assertFalse([a for a in argvs if SECRET in " ".join(a)])  # never on a command line
        self.assertNotIn(SECRET, r.stderr + r.stdout)  # never logged
        key = os.path.join(self.state_dir, "key.pem")
        self.assertEqual(stat.S_IMODE(os.stat(key).st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(os.stat(self.state_dir).st_mode), 0o700)
        starts = [c["argv"] for c in self.calls("systemctl")]
        self.assertIn(["start", "--no-block", "gdm.service", "gnome-remote-desktop.service"], starts)

    def test_positive_the_daemon_unit_is_the_transports_own(self):
        # [remote.transports.grd-remote-login].unit names the GRD unit once; mios-rdp starts that one.
        self.write_secrets(f"{USER_KEY}=rdpuser\n{PASS_KEY}={SECRET}\n")
        sections = dict(self.sections(), **{"remote.transports.grd-remote-login": {"unit": "grd-test.service"}})
        r = self.run_rdp("gnome", sections=sections)
        self.assertEqual(r.returncode, 0, r.stderr)
        starts = [c["argv"] for c in self.calls("systemctl")]
        self.assertIn(["start", "--no-block", "gdm.service", "grd-test.service"], starts)
        # A unit name that is no plain .service falls back to the daemon's own.
        open(self.log, "w").close()
        sections["remote.transports.grd-remote-login"] = {"unit": "x; rm -rf /"}
        r = self.run_rdp("gnome", sections=sections)
        self.assertIn("invalid [remote.gnome].grd_service", r.stderr)
        starts = [c["argv"] for c in self.calls("systemctl")]
        self.assertIn(["start", "--no-block", "gdm.service", "gnome-remote-desktop.service"], starts)

    def test_positive_existing_cert_is_kept(self):
        self.write_secrets(f"{USER_KEY}=rdpuser\n{PASS_KEY}={SECRET}\n")
        self.assertEqual(self.run_rdp("gnome").returncode, 0)
        with open(os.path.join(self.state_dir, "cert.pem")) as f:
            first = f.read()
        self.assertEqual(self.run_rdp("gnome").returncode, 0)
        with open(os.path.join(self.state_dir, "cert.pem")) as f:
            self.assertEqual(f.read(), first)

    def test_negative_unset_credentials_touch_nothing(self):
        self.write_secrets(f"{USER_KEY}=rdpuser\n")
        r = self.run_rdp("gnome")
        self.assertEqual(r.returncode, 0, r.stderr)  # fails open: the boot is never blocked
        self.assertEqual(self.calls("grdctl"), [])
        self.assertEqual(self.calls("systemctl"), [])
        self.assertFalse(os.path.exists(self.state_dir))
        self.assertIn(PASS_KEY, r.stderr)

    def test_negative_grdctl_failure_starts_nothing(self):
        self.write_secrets(f"{USER_KEY}=rdpuser\n{PASS_KEY}={SECRET}\n")
        r = self.run_rdp("gnome", FAKE_GRDCTL_RC="1")
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(self.calls("systemctl"), [])
        self.assertNotIn(SECRET, r.stderr)

    def test_wsl_guest_can_hand_gnome_the_forwarded_rdp_port(self):
        self.write_secrets(f"{USER_KEY}=rdpuser\n{PASS_KEY}={SECRET}\n")
        self.virt("wsl", "nat")
        own = self.sections(gnome={"wsl_port_key": "rdp"})
        self.assertEqual(self.run_rdp("gnome", sections=own).returncode, 0)
        self.assertIn(["--system", "rdp", "set-port", "8300"], [c["argv"] for c in self.calls("grdctl")])
        # ...and the [remote.rdp] servers stand down there, so one server binds [ports].rdp.
        for backend in ("xrdp", "native"):
            r = self.run_rdp("enabled", backend, sections=own)
            self.assertEqual(r.returncode, 1, backend)
            self.assertIn("stands down", r.stderr)

    def test_wsl_guest_keeps_rdp_for_the_native_server_by_default(self):
        self.write_secrets(f"{USER_KEY}=rdpuser\n{PASS_KEY}={SECRET}\n")
        self.virt("wsl", "nat")
        self.assertEqual(self.run_rdp("gnome").returncode, 0)
        self.assertIn(["--system", "rdp", "set-port", "8340"], [c["argv"] for c in self.calls("grdctl")])
        self.assertEqual(self.run_rdp("enabled", "xrdp").returncode, 0)

    def test_native_server_binds_no_device_on_a_wsl_nat_guest(self):
        out = os.path.join(self.tmp, "native")
        os.mkdir(out)
        for kind, want in (("wsl", ""), ("none", "tailscale0")):
            with self.subTest(kind=kind):
                self.virt(kind, "nat")
                r = self.run_rdp("native-config", out)
                self.assertEqual(r.returncode, 0, r.stderr)
                with open(os.path.join(out, "native.json")) as f:
                    self.assertEqual(json.load(f)["bind_device"], want)

    def test_bare_metal_keeps_rdp_for_the_mios_desktop(self):
        self.write_secrets(f"{USER_KEY}=rdpuser\n{PASS_KEY}={SECRET}\n")
        self.assertEqual(self.run_rdp("gnome").returncode, 0)
        self.assertIn(["--system", "rdp", "set-port", "8340"], [c["argv"] for c in self.calls("grdctl")])
        self.assertEqual(self.run_rdp("enabled", "xrdp").returncode, 0)  # negative control: xrdp keeps [ports].rdp

    def test_negative_unknown_port_key_refused(self):
        self.write_secrets(f"{USER_KEY}=rdpuser\n{PASS_KEY}={SECRET}\n")
        r = self.run_rdp("gnome", sections=self.sections(gnome={"port_key": "no_such_port"}))
        self.assertEqual(r.returncode, 0, r.stderr)  # fails open: GNOME stays off, the boot goes on
        self.assertIn("invalid [ports].no_such_port", r.stderr)
        self.assertEqual(self.calls("grdctl"), [])
        # ...and asking about [ports].rdp never dies on it (xrdp keeps its gate).
        self.assertEqual(self.run_rdp("enabled", "xrdp", sections=self.sections(gnome={"port_key": "no_such_port"})).returncode, 0)


class TestGnomeSurfaces(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(os.path.join(_ROOT, "usr", "share", "mios", "mios.toml"), "rb") as f:
            cls.ssot = tomllib.load(f)

    @staticmethod
    def _read(*parts):
        with open(os.path.join(_ROOT, *parts)) as f:
            return f.read()

    def test_ssot_port_and_category(self):
        ports = self.ssot["ports"]
        self.assertNotEqual(ports["rdp_gnome"], ports["rdp"])
        cat = ports["categories"]["desktop"]
        self.assertEqual(cat["base"] + cat["stride"] * cat["members"].index("rdp_gnome"), ports["rdp_gnome"])
        self.assertIn("rdp_gnome", self.ssot["urls"]["non_addressable"])

    def test_ssot_gnome_table_points_at_secrets_never_holds_them(self):
        g = self.ssot["remote"]["gnome"]
        self.assertEqual(g["credentials_file"], "/etc/mios/secrets.env")
        self.assertRegex(g["username_key"], r"^[A-Z][A-Z0-9_]*$")
        self.assertRegex(g["password_key"], r"^[A-Z][A-Z0-9_]*$")
        self.assertFalse({"password", "username", "user"} & set(g))  # pointers only (Law 11)
        self.assertTrue(g["state_dir"].startswith("/var/lib/"))
        self.assertIs(self.ssot["remote"]["rdp"]["allow_wsl_host"], True)
        self.assertEqual((g["port_key"], g["wsl_port_key"]), ("rdp_gnome", ""))  # [ports].rdp stays mios-rdp-server's
        fw = self.ssot["firewall"]["windows"]
        for key in ("rdp", "rdp_gnome"):  # the Windows host forwards both, from the tailnet alone
            self.assertIn(key, fw["expose"])
            self.assertIn(key, fw["tailnet_only"])
        self.assertTrue(fw["tailnet_interface"])

    def test_tailnet_route_is_tcp_and_off_by_default(self):
        route = self.ssot["tailscale"]["serve"]["routes"]["rdp_gnome"]
        self.assertEqual((route["proto"], route["upstream"], route["enabled"]), ("tcp", "rdp_gnome", False))
        self.assertEqual(self.ssot["tailscale"]["services"]["rdp-gnome"]["routes"], ["rdp_gnome"])  # svc:rdp-gnome

    def test_units_gate_on_the_credentials(self):
        unit = self._read("usr", "lib", "systemd", "system", "mios-rdp-gnome.service")
        self.assertIn("ExecCondition=/usr/libexec/mios/mios-rdp enabled gnome", unit)
        self.assertIn("ExecStart=/usr/libexec/mios/mios-rdp gnome", unit)
        self.assertIn("WantedBy=multi-user.target", unit)
        drop = self._read("usr", "lib", "systemd", "system", "gnome-remote-desktop.service.d", "20-mios.conf")
        self.assertIn("ExecCondition=+/usr/libexec/mios/mios-rdp enabled gnome", drop)  # root: reads secrets.env
        self.assertIn("After=mios-rdp-gnome.service", drop)
        preset = self._read("usr", "lib", "systemd", "system-preset", "90-mios.preset").splitlines()
        self.assertIn("enable mios-rdp-gnome.service", preset)
        self.assertNotIn("enable gdm.service", preset)  # started per boot by mios-rdp gnome, never enabled
        phase = self._read("automation", "58-gnome-remote-desktop.sh")
        self.assertIn("systemctl enable mios-rdp-firewall.service mios-rdp-gnome.service", phase)


if __name__ == "__main__":
    unittest.main(verbosity=2)
