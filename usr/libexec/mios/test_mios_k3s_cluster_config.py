#!/usr/bin/env python3
# AI-hint: Two-sided controls for mios-k3s-cluster-config -- [k3s.cluster] role server-init/server renders a cluster-init or join drop-in with a token file path, role agent renders an agent-only join drop-in plus the marker that switches k3s-agent.service on and the server units off, standalone removes both, and bad roles, URLs, node IPs or a missing join token are refused.
# AI-related: usr/libexec/mios/mios-k3s-cluster-config, usr/share/mios/mios.toml, usr/lib/systemd/system/k3s.service, usr/lib/systemd/system/k3s-agent.service, usr/lib/systemd/system/mios-k3s-cluster-config.service
# AI-functions: load_projector, vendor_cluster, vote, section, run_cli, TestRoster, TestRender, TestCli, TestUnitsWired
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

from contextlib import ExitStack
import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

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

def load_agent_guard():
    path = os.path.join(HERE, "mios-k3s-agent-guard")
    loader = importlib.machinery.SourceFileLoader("mios_k3s_agent_guard", path)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


G = load_agent_guard()


def vendor_cluster():
    import tomllib
    with open(os.path.join(ROOT, "usr", "share", "mios", "mios.toml"), "rb") as fh:
        return tomllib.load(fh)["k3s"]["cluster"]


C = vendor_cluster()
FULL = C["servers"]                                   # a full etcd membership
BAD = sorted(set(C["storage_classes"]) - set(C["server_storage"]))  # classes that cannot hold etcd
INIT, SERVER = P.SERVER_ROLES
AGENT = next(r for r in P.ROLES if r and r not in P.SERVER_ROLES)


def vote(machines, agents=(), storage=None):
    return P.voters(machines, list(agents), storage or {}, tuple(C["server_storage"]), C["unlisted_storage"], FULL)


def section(machines, local, role, agents=(), storage=None, member=False):
    cluster = dict(C, role=role, storage=storage or {})
    return P.cluster_section({"k3s": dict(machines=machines, agents=list(agents), machine_name=local, cluster=cluster)},
                             member=member)


class TestRoster(unittest.TestCase):
    fleet = [f"blade{i}" for i in range(FULL)]

    def test_full_fleet_forms_one_cluster(self):
        self.assertEqual(vote(self.fleet), self.fleet)
        self.assertEqual(vote(self.fleet + ["extra"]), self.fleet, "the membership never exceeds [k3s.cluster].servers")

    def test_never_two_voters(self):
        """Every fleet shape up to twice a full membership: an odd count, never two."""
        for size in range(1, 2 * FULL + 1):
            machines = [f"m{i}" for i in range(size)]
            for down in range(size):
                with self.subTest(machines=size, ineligible=down):
                    got = vote(machines, storage={m: BAD[0] for m in machines[:down]})
                    self.assertEqual(len(got) % 2, 1, f"{size} machines, {down} ineligible ran {got}")
                    self.assertNotEqual(len(got), 2)
                    self.assertEqual(got, machines[down:][:len(got)], "the choice is roster order")

    def test_one_ineligible_of_a_full_fleet_runs_one_server(self):
        first, *rest = self.fleet
        for storage, agents in (({first: BAD[0]}, ()), ({}, (first,))):
            with self.subTest(storage=storage, agents=agents):
                self.assertEqual(vote(self.fleet, agents, storage), rest[:1],
                                 f"{FULL} machines with one ineligible must run ONE server, not {FULL - 1}")
        # the machine that would have been the second voter is an agent, and refused as a server
        self.assertEqual(section(self.fleet, rest[1], "", storage={first: BAD[0]})["role"], AGENT)
        with self.assertRaisesRegex(P.ConfigError, rf"fleet of {FULL} machines runs 1 server"):
            section(self.fleet, rest[1], SERVER, storage={first: BAD[0]})
        self.assertEqual(section(self.fleet, rest[0], INIT, storage={first: BAD[0]})["role"], INIT)

    def test_two_eligible_run_one_server(self):
        self.assertEqual(vote(["a", "b"]), ["a"])
        self.assertEqual(section(["a", "b"], "b", "")["role"], AGENT)

    def test_sitting_voter_keeps_its_server_role(self):
        """Two live etcd voters, two eligible machines: the second one restarts as a server.
        Demoting it would cost the cluster its quorum (Dec 21: b550 refused on every restart)."""
        self.assertEqual(section(["a", "b"], "b", SERVER, member=True)["role"], SERVER)
        # with a WSL agent in the roster too (the live b550 + PS5 + X570 shape)
        self.assertEqual(section(["a", "b", "wsl"], "b", SERVER, ["wsl"], member=True)["role"], SERVER)
        # a NEW machine without member data is still refused: the rule for new clusters holds
        with self.assertRaisesRegex(P.ConfigError, "runs 1 server"):
            section(["a", "b"], "b", SERVER, member=False)
        # the exception never makes a second cluster-init, an agent, or a slow disk a voter
        with self.assertRaises(P.ConfigError):
            section(["a", "b"], "b", INIT, member=True)
        with self.assertRaises(P.ConfigError):
            section(["a", "b", "wsl"], "wsl", SERVER, ["wsl"], member=True)
        with self.assertRaisesRegex(P.ConfigError, "refused as a server"):
            section(["a", "b"], "b", SERVER, storage={"b": BAD[0]}, member=True)
        # no role set: still resolves to agent, member data or not
        self.assertEqual(section(["a", "b"], "b", "", member=True)["role"], AGENT)

    def test_etcd_member_reads_the_ssot_dir(self):
        self.assertTrue(C["etcd_member_dir"], "[k3s.cluster].etcd_member_dir must be set in the vendor SSOT")
        with tempfile.TemporaryDirectory() as tmp:
            d = os.path.join(tmp, "member")
            self.assertFalse(P.etcd_member(dict(C, etcd_member_dir=d)), "missing dir")
            os.mkdir(d)
            self.assertFalse(P.etcd_member(dict(C, etcd_member_dir=d)), "empty dir")
            os.mkdir(os.path.join(d, "snap"))
            self.assertTrue(P.etcd_member(dict(C, etcd_member_dir=d)))
            self.assertFalse(P.etcd_member(dict(C, etcd_member_dir="")), "\"\" turns it off")
            doc = {"k3s": dict(machines=["a", "b"], agents=[], machine_name="b",
                               cluster=dict(C, role=SERVER, storage={}, etcd_member_dir=d))}
            self.assertEqual(P.cluster_section(doc)["role"], SERVER, "default reads the dir")

    def test_the_rule_holds_for_a_larger_fleet_size(self):
        # servers = 5: the largest odd count the eligible machines allow, not "5 or 1".
        # Its own numbers only: one server-grade class, every machine on it.
        for eligible, want in ((2, 1), (4, 3), (5, 5), (7, 5)):
            names = [f"m{i}" for i in range(eligible)]
            got = P.voters(names, [], dict.fromkeys(names, "fast"), ("fast",), "slow", 5)
            self.assertEqual(len(got), want, f"{eligible} eligible, sized for 5")
            self.assertEqual(P.quorum(eligible, 5), want)

    def test_agents_do_not_vote(self):
        machines = self.fleet + ["wsl"]
        self.assertEqual(vote(machines, ["wsl"]), self.fleet)
        self.assertEqual(section(machines, "wsl", "", ["wsl"])["role"], AGENT)
        with self.assertRaises(P.ConfigError):
            section(machines, "wsl", SERVER, ["wsl"])
        self.assertEqual(section(machines, self.fleet[1], SERVER, ["wsl"])["role"], SERVER)

    def test_refuse_invalid_rosters(self):
        for machines, agents in [(["a"], ["a"]), (["a"], ["b"]), (["a", "a"], []), (["a"], "a")]:
            with self.subTest(machines=machines, agents=agents), self.assertRaises(P.ConfigError):
                vote(machines, agents)
        with self.assertRaises(P.ConfigError):
            vote(["a", "b"], storage={"a": BAD[0], "b": BAD[0]})
        with self.assertRaises(P.ConfigError):
            section(["a", "b"], "a", INIT, storage={"stranger": C["server_storage"][0]})

    def test_non_server_class_refused_with_a_roster(self):
        for cls in BAD:
            with self.subTest(cls=cls), self.assertRaisesRegex(P.ConfigError, rf"b \({cls}\) refused as a server"):
                section(["a", "b"], "b", SERVER, storage={"b": cls})

    def test_non_server_class_refused_without_a_roster(self):
        """The vendor default has machines = []: the refusal must not depend on a roster."""
        for cls in BAD:
            for role in P.SERVER_ROLES:
                with self.subTest(cls=cls, role=role), self.assertRaisesRegex(P.ConfigError, rf"b \({cls}\) refused as a server"):
                    section([], "b", role, storage={"b": cls})
            self.assertEqual(section([], "b", AGENT, storage={"b": cls})["role"], AGENT)
        ok = C["server_storage"][0]
        self.assertEqual(section([], "b", SERVER, storage={"b": ok})["role"], SERVER)
        self.assertEqual(section([], "", INIT)["role"], INIT, "no classes declared: the unlisted class applies")

    def test_unknown_host_class_fails_closed(self):
        with self.assertRaisesRegex(P.ConfigError, r"\[k3s\]\.machine_name is not set"):
            section([], "", SERVER, storage={"b": BAD[0]})

    def test_policy_is_required_and_odd(self):
        for key, value in (("servers", FULL + 1), ("servers", 0), ("unlisted_storage", "tape"),
                           ("server_storage", C["server_storage"] + ["tape"]), ("storage_classes", [])):
            with self.subTest(key=key, value=value), self.assertRaises(P.ConfigError):
                P.cluster_section({"k3s": {"cluster": dict(C, **{key: value})}})
        for key in ("servers", "storage_classes", "server_storage", "unlisted_storage"):
            with self.subTest(missing=key), self.assertRaises(P.ConfigError):
                P.cluster_section({"k3s": {"cluster": {k: v for k, v in C.items() if k != key}}})
        with self.assertRaises(P.ConfigError):
            section(["a"], "a", INIT, storage={"a": "tape"})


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




class TestMirroredWslFlannel(unittest.TestCase):
    ip = "100.90.1.7"
    host = "100.91.1.8"
    config = {"node-ip": ip, "node-name": "wsl-agent", "flannel-iface": "eth1"}
    opt_in = "wsl-mirrored-node-ip"

    @staticmethod
    def nic(name, address, prefix=32, flags=("UP",)):
        return {"ifname": name, "flags": list(flags), "addr_info": [
            {"family": "inet", "local": address, "prefixlen": prefix},
        ]}

    def mock_probe(self, iface, links=None, mode="mirrored", preferred=None, forced=None):
        if links is None:
            links = [self.nic("eth0", self.ip + "0"), self.nic(iface, self.ip)]
        if preferred is None:
            preferred = [{"dev": iface, "prefsrc": self.ip}]
        if forced is None:
            forced = [{"dev": iface, "from": self.ip}]

        def run(args):
            if args[0].endswith("wslinfo"):
                return mode
            if "address" in args:
                return json.dumps(links)
            if "route" in args:
                return json.dumps(forced if "from" in args else preferred)
            raise AssertionError(f"unexpected probe: {args}")

        return mock.patch.object(G, "_probe", side_effect=run)

    def test_renumbering_keeps_configured_identity(self):
        for iface in ("eth1", "eth2"):
            with self.subTest(iface=iface), self.mock_probe(iface):
                self.assertEqual(G.mirrored_flannel_iface(self.config, self.host), iface)
                self.assertEqual(self.config["node-ip"], self.ip)
                self.assertEqual(self.config["flannel-iface"], "eth1")

    def test_missing_duplicate_and_wrong_prefix_fail_closed(self):
        for links in (
            [self.nic("eth0", self.ip + "0")],
            [self.nic("eth1", self.ip), self.nic("eth2", self.ip)],
            [self.nic("eth2", self.ip, 24)],
            [self.nic("eth2", self.ip, flags=())],
        ):
            with self.subTest(links=links), self.mock_probe("eth2", links=links):
                with self.assertRaises(ValueError):
                    G.mirrored_flannel_iface(self.config, self.host)

    def test_wrong_route_source_and_device_fail_closed(self):
        for preferred, forced in (
            ([{"dev": "eth0", "prefsrc": self.ip}], None),
            ([{"dev": "eth2", "prefsrc": self.ip + "0"}], None),
            ([], None),
            (None, [{"dev": "eth0", "from": self.ip}]),
            (None, [{"dev": "eth2", "from": self.ip + "0"}]),
            ([{"dev": "eth2", "prefsrc": self.ip, "flags": ["linkdown"]}], None),
            (None, [{"dev": "eth2", "from": self.ip, "linkdown": True}]),
        ):
            with self.subTest(preferred=preferred, forced=forced):
                with self.mock_probe("eth2", preferred=preferred, forced=forced), self.assertRaises(ValueError):
                    G.mirrored_flannel_iface(self.config, self.host)

    def test_refuses_nonmirrored_or_unsupported_join_addresses(self):
        with self.mock_probe("eth2", mode="nat"), self.assertRaises(ValueError):
            G.mirrored_flannel_iface(self.config, self.host)
        for value in ("", "join.example.test", "10.0.1.2", self.ip):
            with self.subTest(value=value), self.mock_probe("eth2"), self.assertRaises(ValueError):
                G.mirrored_flannel_iface(self.config, value)

    def test_native_units_keep_original_execstart_and_opt_in_preserves_guard(self):
        with mock.patch.object(G, "_probe", side_effect=AssertionError("unexpected probe")):
            self.assertEqual(G.render_service("tailscale0"), G.SERVICE)
            self.assertEqual(G.render_service("eth1"), G.SERVICE)
            self.assertIn("ExecStart=/usr/bin/k3s agent", G.SERVICE)
            mirrored = G.render_service(self.opt_in)
            self.assertEqual(mirrored.replace(
                "ExecStart=/usr/libexec/mios/mios-k3s-agent-guard --start",
                "ExecStart=/usr/bin/k3s agent",
            ), G.SERVICE)
            self.assertIn("ExecCondition=/usr/libexec/mios/mios-k3s-agent-guard", mirrored)
        with mock.patch.object(G, "check_agent", return_value=(self.config, self.host)), \
                mock.patch.object(G, "_flannel_mode", return_value="tailscale0"), \
                mock.patch.object(os, "execv") as execute, self.assertRaises(ValueError):
            G.start_agent()
        execute.assert_not_called()

    def test_rejects_config_and_identity_environment_overrides(self):
        for key, value in (("K3S_CONFIG_FILE", "/other.yaml"), ("K3S_URL", "https://other"),
                           ("K3S_NODE_IP", "100.64.0.1"), ("K3S_NODE_NAME", "other-node")):
            with self.subTest(key=key), mock.patch.dict(os.environ, {key: value}, clear=True), \
                    mock.patch.object(G, "check_agent", return_value=(self.config, self.host)), \
                    mock.patch.object(G, "_flannel_mode", return_value=self.opt_in), \
                    mock.patch.object(os, "execv") as execute, self.assertRaises(ValueError):
                G.start_agent()
                execute.assert_not_called()

    def test_general_projector_refuses_native_opt_in_without_writes(self):
        for role in (AGENT, INIT, SERVER):
            with self.subTest(role=role), self.assertRaisesRegex(P.ConfigError, "native K3s agent guard"):
                P.render(dict(C, role=role, server_url=f"https://{self.host}:8450",
                              flannel_iface=self.opt_in), self.ip)

    def test_opted_in_start_forwards_only_interface_and_refuses_guard_failure(self):
        with mock.patch.object(G, "check_agent", return_value=(self.config, self.host)), \
                mock.patch.object(G, "_flannel_mode", return_value=self.opt_in), self.mock_probe("eth2"), \
                mock.patch.object(os, "execv") as execute:
            G.start_agent()
            execute.assert_called_once_with("/usr/bin/k3s", ["k3s", "agent", "--flannel-iface", "eth2"])
        with mock.patch.object(G, "check_agent", side_effect=ValueError("unsafe state")), \
                mock.patch.object(os, "execv") as execute, self.assertRaises(ValueError):
            G.start_agent()
        execute.assert_not_called()



class TestNativeProjectorOwner(unittest.TestCase):
    guard = str(G.GUARD)
    object_path = "/org/freedesktop/systemd1/unit/mios_2dk3s_2eservice"
    safe_dropin = "/etc/systemd/system/mios-k3s.service.d/99-native-flannel.conf"

    @staticmethod
    def command(path, *args, ignore=False):
        return [path, [path, *args], ignore, 0, 0, 0, 0, 0, 0, 0]

    def condition(self, properties=None, *, same_inode=True, text=None, network="mirrored", check=None):
        props = {
            "GetUnit": [self.object_path],
            "FragmentPath": str(G.UNIT),
            "NeedDaemonReload": False,
            "DropInPaths": [self.safe_dropin],
            "ExecCondition": [self.command(self.guard)],
            "ExecStart": [self.command(self.guard, "--start")],
            "ExecStartPre": [
                self.command("/sbin/modprobe", "br_netfilter", ignore=True),
                self.command("/sbin/modprobe", "overlay", ignore=True),
            ],
            "ExecStartPost": [],
            **(properties or {}),
        }

        def read_bus(args, _type):
            return props["GetUnit" if args[0] == "call" else args[-1]]

        with ExitStack() as ctx:
            ctx.enter_context(mock.patch.object(G, "_flannel_mode", return_value=G.WSL_MIRRORED_IFACE))
            files = ctx.enter_context(mock.patch.object(G, "_root_owned_regular"))
            ctx.enter_context(mock.patch.object(Path, "samefile", return_value=same_inode))
            ctx.enter_context(mock.patch.object(Path, "read_text", return_value=(
                G.PROJECTOR_CONDITION if text is None else text
            )))
            ctx.enter_context(mock.patch.object(G, "check_agent", side_effect=check))
            ctx.enter_context(mock.patch.object(G, "_probe", return_value=network))
            bus = ctx.enter_context(mock.patch.object(G, "_bus_value", side_effect=read_bus))
            with mock.patch("builtins.print"):
                status = G.allow_role_projection()
        return status, files, bus

    def test_non_opt_in_continues_without_local_owner_or_bus_probe(self):
        for iface in ("tailscale0", "eth1", ""):
            with self.subTest(iface=iface), mock.patch.object(G, "_flannel_mode", return_value=iface):
                with mock.patch.object(G, "_verify_native_projection_owner") as owner:
                    self.assertEqual(G.allow_role_projection(), 0)
                    owner.assert_not_called()

    def test_proven_exact_native_owner_skips_projector(self):
        status, files, bus = self.condition()
        self.assertEqual(status, 1)
        self.assertEqual([c.args[0] for c in files.call_args_list],
                         [G.UNIT, G.GUARD, G.PROJECTOR_DROPIN, Path(self.safe_dropin)])
        self.assertEqual(bus.call_args_list[0].args[0][0], "call")
        self.assertTrue(all(c.args[0][0] == "get-property" for c in bus.call_args_list[1:]))

    def test_unproven_opt_in_fails_closed(self):
        for kwargs in (
            {"same_inode": False},
            {"text": G.PROJECTOR_CONDITION + "\n"},
            {"network": "nat"},
            {"check": ValueError("conflicting projected role")},
        ):
            with self.subTest(kwargs=kwargs):
                self.assertEqual(self.condition(**kwargs)[0], 255)
        for prop, value in (
            ("GetUnit", "not the typed object-path array"),
            ("GetUnit", ["not/a/loaded/unit"]),
            ("FragmentPath", "/run/systemd/generator/mios-k3s.service"),
            ("NeedDaemonReload", True),
            ("DropInPaths", ["/run/systemd/system/mios-k3s.service.d/override.conf"]),
            ("ExecCondition", [self.command(self.guard, ignore=True)]),
            ("ExecStart", [self.command("/usr/bin/k3s", "agent")]),
            ("ExecStart", [self.command(self.guard, "--start"), self.command("/bin/false")]),
            ("ExecStartPre", [self.command("/usr/libexec/mios/mios-k3s-cluster-config")]),
            ("ExecStartPost", [self.command("/usr/libexec/mios/mios-k3s-cluster-config")]),
        ):
            with self.subTest(prop=prop):
                self.assertEqual(self.condition({prop: value})[0], 255)

    def test_root_owned_regular_path_must_not_be_symlink_writable_or_empty(self):
        path = mock.Mock(spec=Path)
        path.resolve.return_value = path
        trusted = dict(st_mode=stat.S_IFREG | 0o644, st_uid=0, st_size=120)
        path.lstat.return_value = SimpleNamespace(**trusted)
        G._root_owned_regular(path)
        for changes in (
            {"st_mode": stat.S_IFLNK | 0o777},
            {"st_mode": stat.S_IFREG | 0o664},
            {"st_uid": 1000},
            {"st_size": 0},
        ):
            path.lstat.return_value = SimpleNamespace(**{**trusted, **changes})
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                G._root_owned_regular(path)
        path.lstat.return_value = SimpleNamespace(**trusted)
        path.resolve.return_value = Path("/other/owner")
        with self.assertRaises(ValueError):
            G._root_owned_regular(path)

    def test_projection_dropin_is_single_condition_and_default_unit_is_untouched(self):
        output = subprocess.check_output([sys.executable, G.__file__, "--render-projector-dropin"], text=True)
        self.assertEqual(output, "[Service]\nExecCondition=" + self.guard + " --allow-role-projection\n")
        self.assertIn("ExecStart=/usr/bin/k3s agent", G.SERVICE)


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

    TIMINGS = {"etcd_heartbeat_ms": 500, "etcd_election_ms": 5000,
               "lease_duration_s": 60, "lease_renew_s": 40, "lease_retry_s": 10}

    def test_server_gets_tailnet_timings(self):
        text = P.render({"role": "server", "server_url": "https://h:8450", "token_file": "/x", **self.TIMINGS})
        lines = text.splitlines()
        self.assertIn("etcd-arg+:", lines)
        self.assertIn('  - "heartbeat-interval=500"', lines)
        self.assertIn('  - "election-timeout=5000"', lines)
        for component in ("kube-controller-manager-arg+:", "kube-scheduler-arg+:",
                          "kube-cloud-controller-manager-arg+:"):
            self.assertIn(component, lines)
        self.assertEqual(3, lines.count('  - "leader-elect-lease-duration=60s"'))
        self.assertEqual(3, lines.count('  - "leader-elect-renew-deadline=40s"'))
        self.assertEqual(3, lines.count('  - "leader-elect-retry-period=10s"'))
        self.assertNotIn("etcd-arg:", lines)

    def test_agent_never_gets_server_timings(self):
        text = P.render({"role": "agent", "server_url": "https://h:8450", "token_file": "/x", **self.TIMINGS})
        for flag in ("etcd-arg", "leader-elect", "kube-"):
            self.assertNotIn(flag, text)

    def test_unset_timings_keep_k3s_defaults(self):
        text = P.render({"role": "server-init", "token_file": "/x"})
        self.assertNotIn("etcd-arg", text)
        self.assertNotIn("leader-elect", text)

    def test_bad_timings_refused(self):
        base = {"role": "server-init", "token_file": "/x"}
        for bad in ({"etcd_heartbeat_ms": 500},                                  # election missing
                    {"etcd_heartbeat_ms": 500, "etcd_election_ms": 1000},        # < 5x heartbeat
                    {"etcd_heartbeat_ms": -1, "etcd_election_ms": 5000},
                    {"lease_duration_s": 60, "lease_renew_s": 60, "lease_retry_s": 10},
                    {"lease_duration_s": 60, "lease_renew_s": 40}):
            with self.assertRaises(P.ConfigError, msg=bad):
                P.render({**base, **bad})

    def test_vendor_timings_are_valid(self):
        import tomllib
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            section = tomllib.load(fh)["k3s"]["cluster"]
        text = P.render({**section, "role": "server-init"})
        self.assertIn("etcd-arg+:", text)
        self.assertIn("kube-controller-manager-arg+:", text)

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

    def test_both_server_roles_project_node_ip_for_native_and_quadlet(self):
        for role in ("server-init", "server"):
            with self.subTest(role=role):
                section = {
                    "role": role,
                    "token_file": "/x",
                    "server_url": "https://peer.example:8450",
                }
                self.assertNotIn("node-ip", P.render(section))
                text = P.render(section, node_ip="100.64.0.5, fd7a:115c:a1e0::5")
                self.assertIn('node-ip: "100.64.0.5,fd7a:115c:a1e0::5"', text)
                with self.assertRaises(P.ConfigError):
                    P.render(section, node_ip="127.0.0.1")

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

    def test_native_server_writes_configured_peer_ip_without_changing_role(self):
        with open(self.host, "w") as fh:
            fh.write(
                '[k3s]\nnode_ip = "100.64.0.5"\n'
                f'[k3s.cluster]\nrole = "server"\nserver_url = "https://100.67.64.122:8450"\ntoken_file = "{self.token}"\n'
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
        self.assertFalse(os.path.exists(self.marker))
        with open(self.token) as fh:
            self.assertEqual(fh.read(), "shared\n")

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
