#!/usr/bin/python3 -I
# AI-hint: Tests for usr/libexec/mios/mios-wsl-sshd-ports and the sshd.service drop-in that runs it: off by default ([remote.transports.ssh].wsl_mirrored_drop_admin); switched on, under WSL mirrored networking the guest's sshd drops [ports].ssh from its configured ports and keeps the rest, podman's machine port too (the Windows host's admin sshd holds [ports].ssh on the shared ports); NAT guests, Blades and bare metal keep their configured ports; a failing helper never stops sshd. Fake systemd-detect-virt, wslinfo, sshd -T and mios-toml-get only.
# AI-related: usr/libexec/mios/mios-wsl-sshd-ports, usr/share/mios/mios.toml [remote.transports.ssh] [units."sshd.service.d/10-mios-wsl2.conf"], usr/lib/systemd/system/sshd.service.d/10-mios-wsl2.conf
from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import tomllib
import unittest

sys.dont_write_bytecode = True
_ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
_TOOL = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-wsl-sshd-ports")
_TOML = os.path.join(_ROOT, "usr", "share", "mios", "mios.toml")
_UNIT = os.path.join(_ROOT, "usr", "lib", "systemd", "system", "sshd.service.d", "10-mios-wsl2.conf")


def _bin(d: str, name: str, body: str) -> None:
    p = os.path.join(d, name)
    with open(p, "w", encoding="utf-8") as f:
        f.write("#!/bin/sh\n" + body + "\n")
    os.chmod(p, 0o755)


class WslSshdPorts(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.bin = os.path.join(self.tmp.name, "bin")
        os.mkdir(self.bin)
        with open(_TOML, "rb") as f:
            ports = tomllib.load(f)["ports"]
        self.ssh, self.ssh_wsl = ports["ssh"], ports["ssh_wsl"]
        self.switch("true")

    def switch(self, value: str) -> None:
        _bin(self.bin, "mios-toml-get",
             f'case "$1 $2" in "ports ssh_wsl") echo {self.ssh_wsl};; "ports ssh") echo {self.ssh};; '
             f'"remote.transports.ssh wsl_mirrored_drop_admin") echo {value};; *) exit 1;; esac')

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def run_tool(self, virt: str, mode: str, sshd_t: str | None = None) -> str:
        _bin(self.bin, "systemd-detect-virt", f"echo {virt}")
        # sshd -T as OpenSSH 10 prints it on the X570 guest: 09-mios-ssh-port.conf ([ports].ssh, [ports].ssh_wsl) and podman's machine port.
        if sshd_t is None:
            sshd_t = f"Port {self.ssh_wsl}\\nPort {self.ssh}\\nPort 54109\\nListenAddress [::]:{self.ssh}"
        _bin(self.bin, "sshd", f'[ "$1 $2" = "-T -C" ] && printf "%b\\n" "{sshd_t}"' if sshd_t else "exit 255")
        _bin(self.bin, "wslinfo", f'[ "$1" = --networking-mode ] && echo {mode}')
        out = os.path.join(self.tmp.name, "run", "mios", "sshd-wsl.env")
        env = {"PATH": self.bin + ":/usr/bin:/bin", "MIOS_WSL_SSHD_ENV": out,
               "MIOS_TOML_GET": os.path.join(self.bin, "mios-toml-get"), "MIOS_SSHD": os.path.join(self.bin, "sshd")}
        subprocess.run([sys.executable, "-I", _TOOL], env=env, check=True, capture_output=True, text=True)
        with open(out, encoding="utf-8") as f:
            return f.read()

    def test_mirrored_guest_drops_the_admin_port_and_keeps_podmans(self) -> None:
        self.assertNotEqual(self.ssh, self.ssh_wsl)
        self.assertEqual(self.run_tool("wsl", "mirrored"), f"MIOS_SSHD_PORTS=-p {self.ssh_wsl} -p 54109\n")

    def test_mirrored_guest_keeps_the_wsl_ssh_port_and_without_a_port_list_its_configuration(self) -> None:
        self.assertEqual(self.run_tool("wsl", "mirrored", f"Port {self.ssh}"), f"MIOS_SSHD_PORTS=-p {self.ssh_wsl}\n")
        # sshd -T failed (it refuses Match blocks without -C, for one): nothing changes, podman's port stays.
        self.assertEqual(self.run_tool("wsl", "mirrored", ""), "MIOS_SSHD_PORTS=\n")

    def test_off_by_default_and_off_keeps_the_configured_ports(self) -> None:
        with open(_TOML, "rb") as f:
            self.assertIs(tomllib.load(f)["remote"]["transports"]["ssh"]["wsl_mirrored_drop_admin"], False)
        self.switch("false")
        self.assertEqual(self.run_tool("wsl", "mirrored"), "MIOS_SSHD_PORTS=\n")
        self.switch("")
        self.assertEqual(self.run_tool("wsl", "mirrored"), "MIOS_SSHD_PORTS=\n", "an unreadable switch is off")

    def test_nat_guests_and_other_machines_keep_their_ports(self) -> None:
        self.assertEqual(self.run_tool("wsl", "nat"), "MIOS_SSHD_PORTS=\n")
        self.assertEqual(self.run_tool("none", "mirrored"), "MIOS_SSHD_PORTS=\n")
        self.assertEqual(self.run_tool("kvm", ""), "MIOS_SSHD_PORTS=\n")

    def test_the_drop_in_runs_it_and_a_failure_never_stops_sshd(self) -> None:
        with open(_TOML, "rb") as f:
            svc = tomllib.load(f)["units"]["sshd.service.d/10-mios-wsl2.conf"]["Service"]
        self.assertEqual(svc["ExecStartPre"], "-/usr/libexec/mios/mios-wsl-sshd-ports")
        self.assertEqual(svc["EnvironmentFile"], "-/run/mios/sshd-wsl.env")
        self.assertEqual(svc["ExecStart"], ["", "/usr/sbin/sshd -D $OPTIONS $MIOS_SSHD_PORTS"])
        with open(_UNIT, encoding="utf-8") as f:
            unit = f.read()
        for line in ("ExecStartPre=-/usr/libexec/mios/mios-wsl-sshd-ports",
                     "EnvironmentFile=-/run/mios/sshd-wsl.env", "ExecStart=\n",
                     "ExecStart=/usr/sbin/sshd -D $OPTIONS $MIOS_SSHD_PORTS"):
            self.assertIn(line, unit)


if __name__ == "__main__":
    unittest.main()
