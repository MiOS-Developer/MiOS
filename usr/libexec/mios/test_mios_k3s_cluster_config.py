#!/usr/bin/env python3
# AI-hint: Two-sided controls for mios-k3s-cluster-config -- [k3s.cluster] role server-init/server renders a cluster-init or join drop-in with a token file path, role agent renders an agent-only join drop-in plus the marker that switches k3s-agent.service on and the server units off, standalone removes both, and bad roles, URLs, node IPs or a missing join token are refused.
# AI-related: usr/libexec/mios/mios-k3s-cluster-config, usr/share/mios/mios.toml, usr/share/containers/systemd/mios-k3s.container, usr/lib/systemd/system/k3s.service, usr/lib/systemd/system/k3s-agent.service, usr/lib/systemd/system/mios-k3s-cluster-config.service
# AI-functions: load_projector, run_cli, TestRender, TestCli, TestUnitsWired
"""WHEN a Blade's [k3s.cluster] names a role THE SYSTEM SHALL render the k3s
config drop-in that inits or joins the one embedded-etcd cluster (ADR-0031), and
SHALL refuse a role or address it cannot render instead of starting a second
control plane.

Negative control: before this change `k3s server` ran with no cluster flags on
every Blade (hazard k3s-multi-server); TestUnitsWired fails on that tree because
neither unit runs the projector. All files live in scratch directories.

Agent role (lane agent-role): before it, role = "agent" was refused and no unit ran
`k3s agent`; TestRender.test_agent, TestCli.test_agent_* and TestUnitsWired.test_agent_*
fail on that tree.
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


class TestRoster(unittest.TestCase):
    def test_agents_do_not_vote(self):
        machines = ["primary", "wsl", "cloud"]
        self.assertEqual(P.voters(machines, ["wsl"]), ["primary", "cloud"])
        cfg = dict(machines=machines, agents=["wsl"], machine_name="wsl")
        self.assertEqual(P.cluster_section({"k3s": cfg})["role"], "agent")
        with self.assertRaises(P.ConfigError):
            P.cluster_section({"k3s": dict(cfg, cluster={"role": "server"})})
        self.assertEqual(P.cluster_section({"k3s": dict(cfg, machine_name="cloud", cluster={"role": "server"})})["role"], "server")

    def test_refuse_invalid_rosters(self):
        for machines, agents in [(["a"], ["a"]), (["a"], ["b"]), (["a","b","c"], ["b","c"]), (["a","a"], []), (["a"], "a")]:
            with self.assertRaises(P.ConfigError):
                P.voters(machines, agents)
        self.assertEqual(P.voters(["a","b"], []), ["a"])
        self.assertEqual(P.voters(["a","b","c","d"], ["b"]), ["a","c","d"])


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

    def test_tls_san_appends_to_base_config(self):
        text = P.render({"role": "server", "server_url": "https://h:8450", "token_file": "/x", "tls_san": ["a.ts.net"]})
        lines = text.splitlines()
        self.assertIn("tls-san+:", lines)
        self.assertNotIn("tls-san:", lines)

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

    def test_agent(self):
        text = P.render(
            {
                "role": "agent",
                "server_url": "https://100.67.64.122:8450",
                "token_file": "/etc/rancher/k3s/cluster-token",
                "flannel_iface": "tailscale0",
                "tls_san": ["k3s.example.ts.net"],
                "etcd_snapshot_retention": 14,
            },
            node_ip="100.64.0.5",
        )
        self.assertIn('server: "https://100.67.64.122:8450"', text)
        self.assertIn('token-file: "/etc/rancher/k3s/cluster-token"', text)
        self.assertIn('flannel-iface: "tailscale0"', text)
        self.assertIn('node-ip: "100.64.0.5"', text)
        for server_only in ("cluster-init", "tls-san", "etcd-snapshot-retention"):
            self.assertNotIn(server_only, text)

    def test_agent_node_ip_optional_and_dual_stack(self):
        base = {"role": "agent", "server_url": "https://h:8450", "token_file": "/x"}
        self.assertNotIn("node-ip", P.render(base))
        self.assertIn('node-ip: "100.64.0.5,fd7a:115c:a1e0::5"', P.render(base, node_ip=" 100.64.0.5 , fd7a:115c:a1e0::5 "))
        for bad in ("not-an-ip", "127.0.0.1", "0.0.0.0", "100.64.0.5,100.64.0.6", "1.2.3.4,::1,5.6.7.8"):
            with self.subTest(node_ip=bad), self.assertRaises(P.ConfigError):
                P.render(base, node_ip=bad)

    def test_servers_ignore_node_ip(self):
        # Servers get --node-ip on the Quadlet Exec (mios-gen); the drop-in stays as before.
        section = {"role": "server-init", "token_file": "/x"}
        self.assertEqual(P.render(section), P.render(section, node_ip="100.64.0.5"))

    def test_refusals(self):
        bad = [
            {"role": "agent", "token_file": "/x"},
            {"role": "agent", "server_url": "http://h:8450", "token_file": "/x"},
            {"role": "agent", "server_url": "https://h:8450", "token_file": "relative"},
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
        self.marker = os.path.join(self.dir, P.AGENT_MARKER)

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
        self.assertEqual(r.stdout, "")
        self.assertFalse(os.path.exists(self.dropin))
        self.assertFalse(os.path.exists(self.marker))
        self.assertEqual(os.listdir(self.dir), [])
        c = run_cli(self.host, self.dir, "--check")
        self.assertEqual((c.returncode, c.stdout), (0, "# standalone: no cluster drop-in\n"))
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

    def test_agent_writes_dropin_and_marker_then_standalone_removes_them(self):
        with open(self.host, "w") as fh:
            fh.write(
                '[k3s]\nnode_ip = "100.64.0.5"\n'
                f'[k3s.cluster]\nrole = "agent"\nserver_url = "https://100.67.64.122:8450"\ntoken_file = "{self.token}"\n'
            )
        os.makedirs(self.dir)
        with open(self.token, "w") as fh:
            fh.write("shared\n")
        r = run_cli(self.host, self.dir)
        self.assertEqual(r.returncode, 0, r.stderr)
        with open(self.dropin) as fh:
            text = fh.read()
        self.assertIn('server: "https://100.67.64.122:8450"', text)
        self.assertIn('node-ip: "100.64.0.5"', text)
        self.assertNotIn("cluster-init", text)
        self.assertTrue(os.path.isfile(self.marker))
        with open(self.token) as fh:
            self.assertEqual(fh.read(), "shared\n", "an agent never mints the cluster token")

        self.host_role("server", "https://100.67.64.122:8450")
        self.assertEqual(run_cli(self.host, self.dir).returncode, 0)
        self.assertFalse(os.path.exists(self.marker), "a server must not keep the agent marker")

        self.host_role("agent", "https://100.67.64.122:8450")
        self.assertEqual(run_cli(self.host, self.dir).returncode, 0)
        self.host_role("")
        r = run_cli(self.host, self.dir)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(os.path.exists(self.dropin))
        self.assertFalse(os.path.exists(self.marker))

    def test_agent_without_token_writes_nothing(self):
        self.host_role("agent", "https://100.67.64.122:8450")
        r = run_cli(self.host, self.dir)
        self.assertEqual(r.returncode, 3)
        self.assertIn("missing", r.stderr)
        self.assertFalse(os.path.exists(self.token))
        self.assertFalse(os.path.exists(self.dropin))
        self.assertFalse(os.path.exists(self.marker))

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

    def marker_path(self):
        # The units name the marker under the default config dir the projector writes to.
        return os.path.join("/etc/rancher/k3s", P.AGENT_MARKER)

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
