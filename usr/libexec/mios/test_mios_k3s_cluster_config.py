#!/usr/bin/env python3
# AI-hint: Two-sided controls for mios-k3s-cluster-config -- [k3s.cluster] role server-init/server renders a cluster-init or join drop-in with a token file path, standalone removes it, and bad roles, URLs or a missing join token are refused.
# AI-related: usr/libexec/mios/mios-k3s-cluster-config, usr/share/mios/mios.toml, usr/share/containers/systemd/mios-k3s.container, usr/lib/systemd/system/k3s.service
# AI-functions: load_projector, run_cli, TestRender, TestCli, TestUnitsWired
"""WHEN a Blade's [k3s.cluster] names a role THE SYSTEM SHALL render the k3s
config drop-in that inits or joins the one embedded-etcd cluster (ADR-0031), and
SHALL refuse a role or address it cannot render instead of starting a second
control plane.

Negative control: before this change `k3s server` ran with no cluster flags on
every Blade (hazard k3s-multi-server); TestUnitsWired fails on that tree because
neither unit runs the projector. All files live in scratch directories.
"""

from __future__ import annotations

import importlib.machinery
import importlib.util
import os
import stat
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
SCRIPT = os.path.join(HERE, "mios-k3s-cluster-config")


def load_projector():
    loader = importlib.machinery.SourceFileLoader("mios_k3s_cluster_config", SCRIPT)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


P = load_projector()


def run_cli(host_toml, config_dir, *args):
    vendor = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")
    env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
    env.update(
        MIOS_VENDOR_TOML=vendor,
        MIOS_VENDOR_TOML_D="/nonexistent",
        MIOS_HOST_TOML=host_toml,
        MIOS_HOST_TOML_D="/nonexistent",
        MIOS_K3S_CONFIG_DIR=config_dir,
    )
    return subprocess.run([sys.executable, SCRIPT, *args], env=env, capture_output=True, text=True)


class TestRender(unittest.TestCase):
    def test_standalone_renders_nothing(self):
        self.assertIsNone(P.render({"role": ""}))

    def test_server_init(self):
        text = P.render(
            {
                "role": "server-init",
                "token_file": "/etc/rancher/k3s/cluster-token",
                "flannel_iface": "tailscale0",
                "tls_san": ["k3s.example.ts.net"],
                "etcd_snapshot_retention": 14,
            }
        )
        self.assertIn("cluster-init: true", text)
        self.assertIn('token-file: "/etc/rancher/k3s/cluster-token"', text)
        self.assertIn('flannel-iface: "tailscale0"', text)
        self.assertIn('  - "k3s.example.ts.net"', text)
        self.assertNotIn("server:", text)

    def test_server_join(self):
        text = P.render(
            {
                "role": "server",
                "server_url": "https://100.67.64.122:8450",
                "token_file": "/etc/rancher/k3s/cluster-token",
            }
        )
        self.assertIn('server: "https://100.67.64.122:8450"', text)
        self.assertNotIn("cluster-init", text)

    def test_refusals(self):
        bad = [
            {"role": "agent", "token_file": "/x"},
            {"role": "leader", "token_file": "/x"},
            {"role": "server", "server_url": "http://h:8450", "token_file": "/x"},
            {"role": "server", "server_url": "https://h", "token_file": "/x"},
            {"role": "server-init", "token_file": "relative"},
            {"role": "server-init", "token_file": "/x", "flannel_iface": "eth0 eth1"},
            {"role": "server-init", "token_file": "/x", "etcd_snapshot_retention": -1},
        ]
        for section in bad:
            with self.subTest(section=section), self.assertRaises(P.ConfigError):
                P.render(section)


class TestCli(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = os.path.join(self.tmp.name, "k3s")
        self.host = os.path.join(self.tmp.name, "host.toml")
        self.dropin = os.path.join(self.dir, "config.yaml.d", P.DROPIN_NAME)
        self.token = os.path.join(self.dir, "cluster-token")

    def tearDown(self):
        self.tmp.cleanup()

    def host_role(self, role, url=""):
        with open(self.host, "w") as fh:
            fh.write(
                f'[k3s.cluster]\nrole = "{role}"\nserver_url = "{url}"\ntoken_file = "{self.token}"\n'
            )

    def test_vendor_default_is_standalone(self):
        with open(self.host, "w") as fh:
            fh.write("")
        r = run_cli(self.host, self.dir)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(os.path.exists(self.dropin))
        self.assertTrue(
            os.path.isdir(self.dir), "the mounted config dir must exist even when standalone"
        )

    def test_init_creates_private_token_then_join_needs_it(self):
        self.host_role("server-init")
        r = run_cli(self.host, self.dir)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(stat.S_IMODE(os.stat(self.token).st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(os.stat(self.dropin).st_mode), 0o600)
        with open(self.dropin) as fh:
            self.assertIn("cluster-init: true", fh.read())
        with open(self.token) as fh:
            token = fh.read()
        self.assertNotIn(token.strip(), open(self.dropin).read())

        os.unlink(self.token)
        self.host_role("server", "https://100.67.64.122:8450")
        r = run_cli(self.host, self.dir)
        self.assertEqual(r.returncode, 3)
        self.assertIn("missing", r.stderr)

    def test_back_to_standalone_removes_dropin(self):
        self.host_role("server-init")
        self.assertEqual(run_cli(self.host, self.dir).returncode, 0)
        self.host_role("")
        r = run_cli(self.host, self.dir)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(os.path.exists(self.dropin))

    def test_bad_role_exits_nonzero(self):
        self.host_role("agent")
        r = run_cli(self.host, self.dir)
        self.assertEqual(r.returncode, 2)
        self.assertFalse(os.path.exists(self.dropin))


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


if __name__ == "__main__":
    unittest.main()
