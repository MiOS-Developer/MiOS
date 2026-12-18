#!/usr/bin/env python3
# AI-hint: Unprivileged tests of native K3s (ADR-0032 D1/D6/D8): the role rule of mios-k3s for 0 to 5 machines (never two voters), config.yaml for a lone server, agents, the first etcd voter and joiners, node_ip parsing, the tailnet identity, manifest rendering and removal of switched-off parts, image lists, the firewall plan, the synchronous-write check, the volume generator, and the SSOT, Cockpit page and fapolicyd rule they rely on. Nothing here runs as root or touches the live machine.
# AI-related: usr/libexec/mios/mios-k3s, usr/lib/systemd/system-generators/mios-k3s-volume, usr/share/mios/k3s/, usr/share/cockpit/mios-cluster/, usr/lib/firewalld/ipsets/mios-cluster.xml, usr/share/mios/mios.toml [k3s]
# AI-doc: usr/share/mios/k3s/README.md
import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import stat
import sys
import tempfile
import tomllib
import unittest
import xml.etree.ElementTree as ET
from contextlib import redirect_stdout
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_toml  # noqa: E402

try:
    import yaml  # PyYAML; used only to prove the rendered files parse
except ImportError:  # pragma: no cover
    yaml = None


def load(name, rel):
    loader = importlib.machinery.SourceFileLoader(name, str(ROOT / rel))
    spec = importlib.util.spec_from_loader(name, loader)
    module = importlib.util.module_from_spec(spec)
    sys.modules[loader.name] = module  # dataclasses look their module up while the class is made
    loader.exec_module(module)
    return module


K3S = load("mios_k3s_under_test", "usr/libexec/mios/mios-k3s")
VOLUME = load("mios_k3s_volume_under_test", "usr/lib/systemd/system-generators/mios-k3s-volume")


def vendor():
    """The vendor tier alone, with [ports] derived: never this machine's host or user files."""
    return mios_toml.load_merged([str(ROOT / "usr/share/mios/mios.toml")])


def with_k3s(data, **changes):
    data = json.loads(json.dumps(data))
    for dotted, value in changes.items():
        cur = data
        parts = dotted.split("__")
        for p in parts[:-1]:
            cur = cur.setdefault(p, {})
        cur[parts[-1]] = value
    return data


IDENT = K3S.Identity(name="mios-b550", fqdn="mios-b550.example.ts.net", node_ip="100.64.0.10",
                     peers={"mios-x570-wsl": "100.64.0.20", "mios-x870e": "100.64.0.30", "mios-d": "100.64.0.40"})


class Roles(unittest.TestCase):
    NAMES = ["mios-b550", "mios-x570-wsl", "mios-x870e", "mios-d", "mios-e"]

    def test_never_two_voters_for_zero_to_five_machines(self):
        for n in range(0, 6):
            machines = self.NAMES[:n]
            members = machines or ["mios-b550"]
            roles = {m: K3S.compute_role(machines, m) for m in members}
            voters = [m for m, r in roles.items() if r.voter]
            self.assertIn(len(voters), (1, 3), f"{n} machines -> {voters}")
            self.assertEqual(voters, K3S.voters(machines) or ["mios-b550"])
            self.assertEqual(sum(r.kind == "server" for r in roles.values()), len(voters))
            self.assertEqual([m for m, r in roles.items() if r.cluster_init], machines[:1] if n >= 3 else [])

    def test_alone_is_a_lone_server_on_sqlite(self):
        role = K3S.compute_role([], "anything")
        self.assertEqual((role.kind, role.voter, role.etcd, role.cluster_init, role.server),
                         ("server", True, False, False, ""))

    def test_two_machines_second_is_an_agent_of_the_first(self):
        role = K3S.compute_role(self.NAMES[:2], "mios-x570-wsl")
        self.assertEqual((role.kind, role.voter, role.etcd, role.server), ("agent", False, False, "mios-b550"))
        first = K3S.compute_role(self.NAMES[:2], "mios-b550")
        self.assertEqual((first.kind, first.etcd, first.cluster_init), ("server", False, False))

    def test_three_machines_vote_and_the_fourth_is_an_agent(self):
        self.assertTrue(K3S.compute_role(self.NAMES[:3], "mios-b550").cluster_init)
        joiner = K3S.compute_role(self.NAMES[:4], "mios-x870e")
        self.assertEqual((joiner.kind, joiner.etcd, joiner.server), ("server", True, "mios-b550"))
        self.assertEqual(K3S.compute_role(self.NAMES[:4], "mios-d").kind, "agent")

    def test_explicit_agents_never_vote_and_keep_the_others_order(self):
        machines = ["mios-x570-wsl", "mios-b550", "mios-x870e"]
        agents = ["mios-x570-wsl"]
        self.assertEqual(K3S.voters(machines, agents), ["mios-b550", "mios-x870e"])
        worker = K3S.compute_role(machines, "mios-x570-wsl", agents=agents)
        self.assertEqual((worker.kind, worker.voter, worker.etcd, worker.server), ("agent", False, True, "mios-b550"))
        first = K3S.compute_role(machines, "mios-b550", agents=agents)
        self.assertEqual((first.kind, first.voter, first.etcd, first.cluster_init), ("server", True, True, True))
        second = K3S.compute_role(machines, "mios-x870e", agents=agents)
        self.assertEqual((second.kind, second.voter, second.server), ("server", True, "mios-b550"))
        # No agents list: unchanged behaviour (three voters).
        self.assertEqual(K3S.voters(machines), machines)
        self.assertEqual(K3S.compute_role(machines, "mios-x570-wsl").kind, "server")

    def test_agents_that_leave_fewer_than_two_voters_are_refused(self):
        with self.assertRaises(K3S.Refused):
            K3S.voters(self.NAMES[:3], self.NAMES[:2])
        with self.assertRaises(K3S.Refused):
            K3S.voters(self.NAMES[:1], self.NAMES[:1])

    def test_agents_must_be_listed_machines(self):
        data = {"k3s": {"machines": self.NAMES[:3], "agents": ["mios-nowhere"]}}
        with self.assertRaises(K3S.Refused):
            K3S.agents_of(data)
        self.assertEqual(K3S.agents_of({"k3s": {"machines": self.NAMES[:3], "agents": ["mios-b550"]}}), ["mios-b550"])

    def test_a_machine_missing_from_a_nonempty_list_is_refused(self):
        with self.assertRaises(K3S.Refused):
            K3S.compute_role(self.NAMES[:2], "mios-x870e")

    def test_rejoin_via_another_voter(self):
        role = K3S.compute_role(self.NAMES[:3], "mios-b550", join_via="mios-x870e")
        self.assertEqual((role.cluster_init, role.server), (False, "mios-x870e"))

    def test_a_first_voter_without_data_joins_and_never_starts_a_second_cluster(self):
        role = K3S.compute_role(self.NAMES[:3], "mios-b550", has_data=False)
        self.assertEqual((role.kind, role.voter, role.cluster_init, role.server), ("server", True, False, "mios-x570-wsl"))
        # A lone server or the first of two has nothing to join: it starts as before.
        self.assertEqual(K3S.compute_role(self.NAMES[:2], "mios-b550", has_data=False).server, "")
        with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR")) as tmp:
            paths = K3S.Paths(tmp)
            self.assertFalse(K3S.has_data(paths))
            os.makedirs(paths.db)
            Path(paths.db, "state.db").write_bytes(b"")
            self.assertTrue(K3S.has_data(paths))  # the SQLite store that --cluster-init converts
            os.unlink(os.path.join(paths.db, "state.db"))
            os.makedirs(os.path.join(paths.db, "etcd", "member"))
            self.assertTrue(K3S.has_data(paths))

    def test_the_list_must_be_names_without_repeats(self):
        for bad in ([1, 2], "mios-b550", ["a", "a"]):
            with self.assertRaises(K3S.Refused):
                K3S.machines_of({"k3s": {"machines": bad}})


class NodeAddress(unittest.TestCase):
    def test_valid(self):
        self.assertEqual(K3S.parse_node_ip(" 100.64.0.10 "), "100.64.0.10")
        self.assertEqual(K3S.parse_node_ip("100.64.0.10, fd7a:115c:a1e0::a"), "100.64.0.10,fd7a:115c:a1e0::a")

    def test_invalid(self):
        for bad in ("not-an-ip", "127.0.0.1", "0.0.0.0", "1.1.1.1,2.2.2.2", "1.1.1.1,::1,2.2.2.2"):
            with self.assertRaises(K3S.Refused, msg=bad):
                K3S.parse_node_ip(bad)

    def test_tailnet_identity(self):
        status = {"Self": {"DNSName": "mios-b550.tail1.ts.net.", "HostName": "B550"},
                  "Peer": {"k1": {"DNSName": "mios-x570-wsl.tail1.ts.net.", "TailscaleIPs": ["fd7a::1", "100.64.0.20"]},
                           "k2": {"DNSName": "", "TailscaleIPs": ["100.64.0.99"]}}}

        def runner(argv, **_):
            return json.dumps(status) if argv[1] == "status" else "100.64.0.10\n"

        ident = K3S.tailnet_identity({"k3s": {"node_ip": ""}}, runner)
        self.assertEqual((ident.name, ident.fqdn, ident.node_ip), ("mios-b550", "mios-b550.tail1.ts.net", "100.64.0.10"))
        self.assertEqual(ident.peers, {"mios-x570-wsl": "100.64.0.20"})
        override = K3S.tailnet_identity({"k3s": {"node_ip": "192.0.2.5"}}, runner)
        self.assertEqual(override.node_ip, "192.0.2.5")

    def test_wsl_guest_uses_its_windows_hosts_tailscale(self):
        """MiOS-Dev on the X570: no tailscaled of its own; mirrored networking gives it the Windows host's tailnet
        address (on eth2 there), and the host's tailscale.exe names it (owner, 5 December)."""
        status = {"Self": {"DNSName": "mios-x570.tail1.ts.net.", "TailscaleIPs": ["100.64.0.20", "fd7a::2"]},
                  "Peer": {"k1": {"DNSName": "mios-b550.tail1.ts.net.", "TailscaleIPs": ["100.64.0.10"]}}}
        links = [{"ifname": "eth1", "addr_info": [{"local": "192.168.1.201"}]}, {"ifname": "eth2", "addr_info": [{"local": "100.64.0.20"}]}]
        calls = []

        def runner(argv, **_):
            calls.append(argv)
            return json.dumps(status) if argv[1] == "status" else json.dumps(links)

        with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR")) as tmp:
            osrelease, cli = os.path.join(tmp, "osrelease"), os.path.join(tmp, "tailscale.exe")
            Path(osrelease).write_text("6.6.87.2-microsoft-standard-WSL2\n")
            Path(cli).write_text("#!/bin/sh\n")
            os.chmod(cli, 0o755)
            data = {"k3s": {"node_ip": ""}, "tailscale": {"status": {"wsl_source": "windows-host", "windows_cli": cli}}}
            old, K3S.OSRELEASE = K3S.OSRELEASE, osrelease
            try:
                ident = K3S.tailnet_identity(data, runner)
                self.assertEqual(calls[0], [cli, "status", "--json"])
                self.assertEqual((ident.name, ident.node_ip, ident.iface, ident.peers), ("mios-x570", "100.64.0.20", "eth2", {"mios-b550": "100.64.0.10"}))
                links[1]["addr_info"] = []       # NAT networking: the guest does not have the host's address
                with self.assertRaises(K3S.Refused):
                    K3S.tailnet_identity(data, runner)
                os.chmod(cli, 0o644)
                with self.assertRaises(K3S.Refused):
                    K3S.tailscale_cli(data)
                self.assertEqual(K3S.tailscale_cli({"tailscale": {"status": {"wsl_source": "guest"}}}), "tailscale")
            finally:
                K3S.OSRELEASE = old


def parse_config(text):
    """config.yaml is one `key: <JSON>` per line; JSON is YAML."""
    out = {}
    for line in text.splitlines():
        if line and not line.startswith("#"):
            key, value = line.split(": ", 1)
            out[key] = json.loads(value)
    if yaml is not None:
        self_check = yaml.safe_load(text)
        assert self_check == out, (self_check, out)
    return out


class Config(unittest.TestCase):
    def setUp(self):
        self.data = vendor()
        self.api = self.data["ports"]["k3s_api"]

    def render(self, machines, me="mios-b550", data=None, **kw):
        role = K3S.compute_role(machines, me)
        ident = K3S.Identity(name=me, fqdn=f"{me}.example.ts.net", node_ip="100.64.0.10", peers={})
        return parse_config(K3S.render_config(data or self.data, ident, role,
                                              selinux=kw.get("selinux", False), labels=kw.get("labels", [])))

    def test_lone_server(self):
        c = self.render([])
        self.assertEqual(c["node-name"], "mios-b550")
        self.assertEqual(c["node-ip"], "100.64.0.10")
        self.assertNotIn("flannel-iface", c)        # [k3s].flannel_iface "" and no tailnet interface known: K3s's own choice
        self.assertEqual(c["https-listen-port"], self.api)
        self.assertEqual(c["write-kubeconfig-mode"], "0600")
        self.assertEqual(c["disable"], ["traefik", "servicelb"])
        self.assertEqual(c["tls-san"], ["mios-b550", "mios-b550.example.ts.net"])
        self.assertEqual((c["cluster-cidr"], c["service-cidr"]), (self.data["k3s"]["cluster_cidr"], self.data["k3s"]["service_cidr"]))
        self.assertIs(c["selinux"], False)
        self.assertNotIn("server", c)
        self.assertNotIn("cluster-init", c)
        self.assertNotIn("token-file", c)  # the token arrives as K3S_TOKEN from the unit's EnvironmentFile

    def test_flannel_runs_over_the_tailnet_interface(self):
        role = K3S.compute_role([], "mios-x570")
        ident = K3S.Identity(name="mios-x570", fqdn="", node_ip="100.64.0.20", peers={}, iface="eth2")
        self.assertEqual(parse_config(K3S.render_config(self.data, ident, role, selinux=False, labels=[]))["flannel-iface"], "eth2")
        data = with_k3s(self.data, k3s__flannel_iface="tailscale0")       # a host may name it
        self.assertEqual(parse_config(K3S.render_config(data, ident, role, selinux=False, labels=[]))["flannel-iface"], "tailscale0")

    def test_a_joiner_dials_the_servers_tailnet_address(self):
        role = K3S.compute_role(["mios-b550", "mios-x570"], "mios-x570")
        ident = K3S.Identity(name="mios-x570", fqdn="", node_ip="100.64.0.20", peers={"mios-b550": "100.64.0.10"}, iface="eth2")
        self.assertEqual(parse_config(K3S.render_config(self.data, ident, role, selinux=False, labels=[]))["server"],
                         f"https://100.64.0.10:{self.api}")

    def test_agent_has_no_server_keys(self):
        c = self.render(["mios-b550", "mios-x570-wsl"], me="mios-x570-wsl", selinux=True)
        self.assertEqual(c["server"], f"https://mios-b550:{self.api}")     # a server the tailnet does not list now: its name
        for key in ("https-listen-port", "disable", "tls-san", "write-kubeconfig-mode", "cluster-init"):
            self.assertNotIn(key, c)
        self.assertIs(c["selinux"], True)

    def test_first_voter_inits_etcd_and_joiners_dial_it(self):
        machines = ["mios-b550", "mios-x570-wsl", "mios-x870e"]
        self.assertIs(self.render(machines)["cluster-init"], True)
        joiner = self.render(machines, me="mios-x870e")
        self.assertEqual(joiner["server"], f"https://mios-b550:{self.api}")
        self.assertNotIn("cluster-init", joiner)

    def test_vip_joins_the_certificate_names(self):
        data = with_k3s(self.data, k3s__vip__address="192.168.1.250")
        self.assertIn("192.168.1.250", self.render([], data=data)["tls-san"])

    def test_labels(self):
        with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR")) as tmp:
            paths = K3S.Paths(tmp)
            role = K3S.compute_role([], "x")
            self.assertEqual(K3S.node_labels(self.data, role, paths, "192.168.1.0-24"),
                             ["mios.dev/voter=true", "mios.dev/lan=192.168.1.0-24"])
            os.makedirs(os.path.join(tmp, "dev"))
            open(os.path.join(tmp, "dev/kvm"), "w").close()
            self.assertIn("mios.dev/kvm=true", K3S.node_labels(self.data, role, paths, ""))

    def test_lan_label(self):
        def runner(argv, **_):
            if "route" in argv:
                return json.dumps([{"dst": "default", "dev": "enp1s0"}])
            return json.dumps([{"addr_info": [{"family": "inet", "local": "192.168.1.88", "prefixlen": 24}]}])
        self.assertEqual(K3S.lan_label(runner), "192.168.1.0-24")
        self.assertEqual(K3S.lan_label(lambda argv, **_: "[]"), "")


class Manifests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-k3s-manifests-", dir=os.environ.get("TMPDIR"))
        self.paths = K3S.Paths(self.tmp)
        shutil.copytree(ROOT / "usr/share/mios/k3s", self.paths.templates)
        self.data = vendor()
        env = mios_toml.emit_exports(self.data)
        os.makedirs(os.path.dirname(self.paths.install_env))
        with open(self.paths.install_env, "w", encoding="utf-8") as fh:
            fh.write("".join(f"{k}={v}\n" for k, v in sorted(env.items()) if "\n" not in v))

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def files(self):
        return sorted(os.listdir(self.paths.manifests))

    def test_headlamp_renders_and_kube_vip_waits_for_an_address(self):
        result = K3S.render_parts(self.data, self.paths)
        self.assertEqual(result["headlamp"], "on")
        self.assertEqual(result["kube-vip"], "off")
        self.assertEqual(self.files(), ["mios-headlamp-00-namespace.yaml", "mios-headlamp-10-accounts.yaml",
                                        "mios-headlamp-20-daemonset.yaml"])
        for name in self.files():
            path = os.path.join(self.paths.manifests, name)
            self.assertEqual(stat.S_IMODE(os.stat(path).st_mode), 0o600)
            text = Path(path).read_text(encoding="utf-8")
            self.assertNotIn("${", text)
            if yaml is not None:
                list(yaml.safe_load_all(text))
        ds = Path(self.paths.manifests, "mios-headlamp-20-daemonset.yaml").read_text(encoding="utf-8")
        loop, port = self.data["network"]["loopback"], self.data["ports"]["headlamp"]
        self.assertIn(f"- -listen-addr={loop}\n", ds)
        self.assertIn(f"- -port={port}\n", ds)
        self.assertIn(f"image: {self.data['image']['sidecars']['headlamp']}\n", ds)
        self.assertIn("imagePullPolicy: Never", ds)
        self.assertIn('node-role.kubernetes.io/control-plane: "true"', ds)
        accounts = Path(self.paths.manifests, "mios-headlamp-10-accounts.yaml").read_text(encoding="utf-8")
        docs = list(yaml.safe_load_all(accounts)) if yaml else []
        if docs:
            binding = [d for d in docs if d["kind"] == "ClusterRoleBinding"]
            self.assertEqual([b["roleRef"]["name"] for b in binding], ["cluster-admin"])
            self.assertEqual(binding[0]["subjects"][0]["name"], self.data["k3s"]["headlamp"]["owner_account"])
            # Headlamp's own account is bound to nothing.
            self.assertNotIn("headlamp", [s["name"] for b in binding for s in b["subjects"]])

    def test_kube_vip_renders_with_an_address(self):
        data = with_k3s(self.data, k3s__vip__address="192.168.1.250", k3s__vip__interface="enp1s0f0np0")
        self.assertEqual(K3S.render_parts(data, self.paths)["kube-vip"], "on")
        ds = Path(self.paths.manifests, "mios-kube-vip-20-daemonset.yaml").read_text(encoding="utf-8")
        self.assertIn('value: "192.168.1.250"', ds)
        self.assertIn('value: "enp1s0f0np0"', ds)
        self.assertIn(f'value: "{self.data["ports"]["k3s_api"]}"', ds)
        self.assertIn(f"image: {self.data['image']['sidecars']['kube_vip']}", ds)
        for flag in ("vip_arp", "cp_enable", "svc_enable"):
            self.assertRegex(ds, rf'name: {flag}\n\s+value: "true"')

    def test_a_switched_off_part_is_taken_away_and_its_objects_deleted_once_ready(self):
        K3S.render_parts(self.data, self.paths)
        off = with_k3s(self.data, k3s__headlamp__enabled=False)
        self.assertEqual(K3S.render_parts(off, self.paths)["headlamp"], "off")
        self.assertEqual(self.files(), [])
        removed = sorted(os.listdir(os.path.join(self.paths.state, "removed")))
        self.assertEqual(len(removed), 3)
        os.makedirs(os.path.dirname(self.paths.kubeconfig), exist_ok=True)
        open(self.paths.kubeconfig, "w").close()  # only a server has the admin kubeconfig
        calls = []

        def fake_run(argv, **kw):
            calls.append((argv, kw.get("input_text")))
            if argv[4:6] == ["get", "node"]:
                return ""
            return ""

        saved = K3S.run
        K3S.run = fake_run
        try:
            K3S.ready(off, self.paths)
        finally:
            K3S.run = saved
        deletes = [c for c in calls if c[0][4:6] == ["delete", "--ignore-not-found"]]
        self.assertEqual(len(deletes), 2, calls)  # the namespace file holds nothing else to delete
        for _argv, body in deletes:
            self.assertNotRegex(body, r"(?m)^kind:\s*Namespace")
        addons = [c[0][-1] for c in calls if "addons.k3s.cattle.io" in c[0]]
        self.assertEqual(sorted(addons), [n[:-5] for n in removed])
        self.assertEqual(os.listdir(os.path.join(self.paths.state, "removed")), [])

    def kubevirt_on(self):
        """[k3s.vms] on with one VM of each kind that K3s runs, rendered by the real mios-vm-rescue
        through [k3s.programs].kubevirt (a wrapper points it at the vendor file and this host file)."""
        host = Path(self.tmp, "host.toml")
        host.write_text('[k3s.vms]\nenabled = true\n'
                        '[k3s.vms.web]\nkind = "image"\nimage = "registry.invalid/web:1"\ncpu = 1\nmemory = "1Gi"\n'
                        '[k3s.vms.files]\nkind = "disk"\nsize = "8Gi"\ncpu = 1\nmemory = "1Gi"\n', encoding="utf-8")
        none = os.path.join(self.tmp, "none")
        wrapper = Path(self.tmp, "mios-vm-rescue")
        wrapper.write_text("#!/bin/sh\n"
                           f"MIOS_VENDOR_TOML='{ROOT}/usr/share/mios/mios.toml' MIOS_HOST_TOML='{host}' "
                           f"MIOS_VENDOR_TOML_D='{none}' MIOS_HOST_TOML_D='{none}' MIOS_USER_TOML='{none}.toml' "
                           f"exec '{sys.executable}' '{ROOT}/usr/libexec/mios/mios-vm-rescue' \"$@\"\n", encoding="utf-8")
        wrapper.chmod(0o755)
        self.assertEqual(self.data["k3s"]["programs"]["kubevirt"], "/usr/libexec/mios/mios-vm-rescue")
        return with_k3s(self.data, k3s__vms__enabled=True, k3s__programs__kubevirt=str(wrapper))

    def test_kubevirt_renders_its_settings_and_the_vms_of_its_program(self):
        data = self.kubevirt_on()
        self.assertEqual(K3S.render_parts(data, self.paths)["kubevirt"], "on")
        names = [n for n in self.files() if n.startswith("mios-kubevirt-")]
        self.assertEqual(names, ["mios-kubevirt-20-kubevirt.yaml", "mios-kubevirt-30-vm-files.yaml",
                                 "mios-kubevirt-30-vm-web.yaml"])
        cr = Path(self.paths.manifests, "mios-kubevirt-20-kubevirt.yaml").read_text(encoding="utf-8")
        self.assertNotRegex(cr, r"\$\{MIOS_[A-Z0-9_]+\}")
        self.assertIn(f'{self.data["k3s"]["labels"]["kvm"]}: "true"', cr)
        disk = Path(self.paths.manifests, "mios-kubevirt-30-vm-files.yaml").read_text(encoding="utf-8")
        self.assertIn(f'namespace: "{self.data["k3s"]["namespace"]}"', disk)
        self.assertEqual(K3S.kept_objects(disk, self.data["k3s"]["labels"]["keep"]), ["PersistentVolumeClaim/files-disk"])
        images = K3S.images_of(self.paths, data)["kubevirt"]
        sidecars = self.data["image"]["sidecars"]
        self.assertEqual(images, sorted({*(sidecars[k] for k in self.data["k3s"]["vms"]["images"]),
                                         "registry.invalid/web:1"}))

    def test_switching_vms_off_deletes_them_but_never_a_kept_disk(self):
        data = self.kubevirt_on()
        K3S.render_parts(data, self.paths)
        off = with_k3s(data, k3s__vms__enabled=False)
        self.assertEqual(K3S.render_parts(off, self.paths)["kubevirt"], "off")
        os.makedirs(os.path.dirname(self.paths.kubeconfig), exist_ok=True)
        open(self.paths.kubeconfig, "w").close()
        calls = []

        def fake_run(argv, **kw):
            calls.append((argv, kw.get("input_text") or ""))
            return ""

        saved = K3S.run
        K3S.run = fake_run
        try:
            K3S.ready(off, self.paths)
        finally:
            K3S.run = saved
        bodies = "\n".join(body for argv, body in calls if argv[4:6] == ["delete", "--ignore-not-found"])
        self.assertIn("kind: \"VirtualMachine\"", bodies)
        self.assertIn("name: \"web\"", bodies)
        self.assertNotIn("PersistentVolumeClaim", bodies)
        addons = sorted(c[0][-1] for c in calls if "addons.k3s.cattle.io" in c[0])
        # The disk VM's add-on record stays, so nothing K3s owns takes the disk along.
        self.assertIn("mios-kubevirt-30-vm-web", addons)
        self.assertIn("mios-kubevirt-20-kubevirt", addons)
        self.assertNotIn("mios-kubevirt-30-vm-files", addons)

    def test_an_unresolved_placeholder_writes_nothing(self):
        os.unlink(self.paths.install_env)
        self.assertEqual(K3S.render_parts(self.data, self.paths)["headlamp"], "unresolved")
        self.assertEqual(self.files(), [])

    def test_images_of_enabled_parts(self):
        images = K3S.images_of(self.paths, self.data)
        self.assertEqual(images["headlamp"], [self.data["image"]["sidecars"]["headlamp"]])
        self.assertNotIn("kube-vip", images)

    def test_without_namespaces(self):
        text = "kind: Namespace\nmetadata: {name: a}\n---\nkind: ServiceAccount\n"
        self.assertEqual(K3S.without_namespaces(text).strip(), "kind: ServiceAccount")

    def test_render_text(self):
        self.assertEqual(K3S.render_text("a ${MIOS_X} b", {"MIOS_X": "1"}), "a 1 b")
        with self.assertRaises(KeyError):
            K3S.render_text("${MIOS_MISSING}", {})


class Firewall(unittest.TestCase):
    def test_server_and_agent_ports(self):
        data = vendor()
        p = data["ports"]
        server = K3S.firewall_rules(data, K3S.compute_role([], "a"))
        self.assertEqual(server, [("tcp", str(p["k3s_api"])), ("tcp", f"{p['k3s_etcd']}-{p['k3s_etcd_peer']}"),
                                  ("udp", str(p["k3s_vxlan"])), ("tcp", str(p["k3s_kubelet"]))])
        self.assertEqual(server[1], ("tcp", "2379-2380"))
        agent = K3S.firewall_rules(data, K3S.compute_role(["a", "b"], "b"))
        self.assertEqual(agent, [("udp", "8472"), ("tcp", "10250")])

    def test_sync_opens_ports_to_the_ipset_only(self):
        data = with_k3s(vendor(), k3s__machines=["mios-b550", "mios-x570-wsl", "mios-offline"])
        calls = []

        def runner(argv, **_):
            calls.append(argv)
            if argv[1] == "--state":
                return "running\n"
            if "--get-zone-of-interface=tailscale0" in argv:
                return "trusted-tailnet\n"
            if argv[1] == "--get-zones":
                return "public trusted trusted-tailnet mios-pods\n"
            if any(a.startswith("--get-zone-of-source=") for a in argv):
                return "trusted\n" if "10.42" in argv[-1] else "no zone\n"
            if argv[-1] == "--get-entries":
                return "100.64.9.9\n"
            return "no\n" if any(a.startswith(("--query-rich-rule", "--query-source", "--query-port")) for a in argv) else ""

        old = K3S.shutil.which
        K3S.shutil.which = lambda _: "/usr/bin/firewall-cmd"
        ident = K3S.Identity(name=IDENT.name, fqdn=IDENT.fqdn, node_ip=IDENT.node_ip, peers=IDENT.peers, iface="tailscale0")
        try:
            K3S.sync_firewall(data, K3S.compute_role([], "mios-b550"), ident, runner)
        finally:
            K3S.shutil.which = old
        # Natively, pod traffic meets the host's firewalld: the pod and Service ranges go to [k3s].pod_zone.
        sources = [a for a in calls if a[-1].startswith("--add-source=")]
        k3s = vendor()["k3s"]
        self.assertEqual(sorted(a[-1] for a in sources),
                         sorted([f"--add-source={k3s['cluster_cidr']}", f"--add-source={k3s['service_cidr']}"] * 2))
        for argv in sources:
            self.assertIn(f"--zone={k3s['pod_zone']}", argv)
        # The pod range an earlier release put in trusted leaves it; pods reach only [k3s].pod_ports of the host.
        self.assertEqual(sorted(a[-1] for a in calls if a[-1].startswith("--remove-source=")), [f"--remove-source={k3s['cluster_cidr']}"] * 2)
        self.assertTrue(all("--zone=trusted" in a for a in calls if a[-1].startswith("--remove-source=")))
        p = vendor()["ports"]
        opened = sorted(a[-1] for a in calls if a[-1].startswith("--add-port="))
        want = [f"--add-port={p['k3s_api']}/tcp", f"--add-port={p['k3s_kubelet']}/tcp", f"--add-port={p['adguard_dns']}/udp", f"--add-port={p['adguard_dns']}/tcp"]
        self.assertEqual(opened, sorted(want * 2))
        self.assertTrue(all(f"--zone={k3s['pod_zone']}" in a for a in calls if a[-1].startswith("--add-port=")))
        with self.assertRaises(K3S.Refused):
            K3S.pod_sources(with_k3s(vendor(), k3s__cluster_cidr="not-a-network"))
        added = [a for a in calls if any(x.startswith("--add-entry=") for x in a)]
        self.assertEqual(sorted(a[-1] for a in added), ["--add-entry=100.64.0.10", "--add-entry=100.64.0.10",
                                                        "--add-entry=100.64.0.20", "--add-entry=100.64.0.20"])
        self.assertEqual(len([a for a in calls if "--remove-entry=100.64.9.9" in a]), 2)
        adds = [a for a in calls if a[-1].startswith("--add-rich-rule=")]
        self.assertEqual(len(adds), 8)  # four openings, permanent and now
        self.assertEqual(sum("--permanent" in a for a in adds), 4)
        for argv in adds:
            self.assertIn("--zone=trusted-tailnet", argv)
            self.assertIn('source ipset="mios-cluster"', argv[-1])
            self.assertTrue(argv[-1].endswith(" accept"))
        calls.clear()
        for bad in ({"pod_zone": "trusted"}, {"pod_zone": "unknown-zone"}, {"pod_ports": ["k3s_api"]}, {"pod_ports": ["nope/tcp"]}):
            with self.assertRaises(K3S.Refused, msg=bad):
                K3S.shutil.which = lambda _: "/usr/bin/firewall-cmd"
                try:
                    K3S.sync_firewall(with_k3s(data, **{f"k3s__{k}": v for k, v in bad.items()}), K3S.compute_role([], "mios-b550"), ident, runner)
                finally:
                    K3S.shutil.which = old
        self.assertFalse([a for a in calls if any(x.startswith("--add") or x.startswith("--remove") for x in a)])


class Check(unittest.TestCase):
    def test_percentile_and_verdict(self):
        samples = list(range(1, 101))
        self.assertEqual(K3S.percentile(samples, 99), 99)
        self.assertEqual(K3S.percentile([5.0], 99), 5.0)
        self.assertTrue(K3S.verdict(samples, 100)["pass"])
        v = K3S.verdict(samples, 99)
        self.assertFalse(v["pass"])  # p99 must be UNDER the limit
        self.assertEqual((v["count"], v["p99_ms"], v["max_ms"]), (100, 99, 100))

    def run_check(self, *argv):
        out = io.StringIO()
        with redirect_stdout(out):
            args = K3S.main.__globals__["argparse"].Namespace(cmd="check", dir=self.tmp, count=20, size=2300,
                                                              limit_ms=None, json=True)
            for k, v in zip(argv[::2], argv[1::2]):
                setattr(args, k, v)
            rc = K3S.check(args, vendor(), K3S.Paths(self.tmp))
        return rc, json.loads(out.getvalue())

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-k3s-check-", dir=os.environ.get("TMPDIR"))

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_real_synchronous_writes_and_the_exit_code(self):
        rc, report = self.run_check("limit_ms", 1e9)
        self.assertEqual((rc, report["count"], report["pass"]), (0, 20, True))
        self.assertEqual(os.listdir(self.tmp), [])  # the probe file is gone
        rc, report = self.run_check("limit_ms", 1e-9)
        self.assertEqual((rc, report["pass"]), (1, False))
        _rc, report = self.run_check()
        self.assertEqual(report["limit_ms"], vendor()["k3s"]["fsync_p99_ms"])

    def test_cli_parser(self):
        with self.assertRaises(SystemExit):
            K3S.main(["nonsense"])


class Volume(unittest.TestCase):
    def test_device_names(self):
        self.assertEqual(VOLUME.volume_device("fedora/k3s"), "/dev/fedora/k3s")
        self.assertEqual(VOLUME.volume_device("/dev/fedora/k3s"), "/dev/fedora/k3s")
        for bad in ("", "k3s", "/dev/../etc", "a/b/c", "fedora/k3s\nWhat=/"):
            self.assertEqual(VOLUME.volume_device(bad), "", bad)

    def test_nothing_while_empty_and_mounts_when_set(self):
        self.assertEqual(VOLUME.render(""), {})
        units = VOLUME.render("/dev/fedora/k3s")
        self.assertIn("What=/dev/fedora/k3s\nWhere=/var/lib/rancher\n", units["var-lib-rancher.mount"])
        self.assertIn("What=/var/lib/rancher/kubelet\nWhere=/var/lib/kubelet\nType=none\nOptions=bind\n",
                      units["var-lib-kubelet.mount"])
        self.assertIn("RequiresMountsFor=/var/lib/rancher /var/lib/kubelet", units["mios-k3s.service.d/50-volume.conf"])

    def test_the_generator_writes_into_its_folder_only(self):
        with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR")) as out:
            old = VOLUME.mios_toml.load_host
            VOLUME.mios_toml.load_host = lambda: {"k3s": {"volume": ""}}
            try:
                VOLUME.main(["gen", out, out, out])
                self.assertEqual(os.listdir(out), [])
                VOLUME.mios_toml.load_host = lambda: {"k3s": {"volume": "fedora/k3s"}}
                VOLUME.main(["gen", out, out, out])
            finally:
                VOLUME.mios_toml.load_host = old
            self.assertEqual(sorted(os.listdir(out)), ["mios-k3s-kubelet-dir.service", "mios-k3s.service.d",
                                                       "var-lib-kubelet.mount", "var-lib-rancher.mount"])


class Tree(unittest.TestCase):
    """What the program relies on in the SSOT and the shipped files."""

    def setUp(self):
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as fh:
            self.ssot = tomllib.load(fh)

    def test_ssot(self):
        k3s = self.ssot["k3s"]
        self.assertEqual(k3s["machines"], [])
        self.assertEqual((k3s["volume"], k3s["flannel_iface"], k3s["fsync_p99_ms"], k3s["lost_after_s"]),
                         ("", "", 10, 300))
        self.assertNotEqual(k3s["pod_zone"], "trusted")
        self.assertEqual(k3s["disable"], ["traefik", "servicelb"])
        self.assertIs(k3s["headlamp"]["enabled"], True)
        self.assertEqual(k3s["vip"], {"address": "", "interface": ""})
        self.assertRegex(self.ssot["versions"]["k3s"], r"^v1\.\d+$")
        self.assertRegex(self.ssot["image"]["sidecars"]["headlamp"], r"^ghcr\.io/headlamp-k8s/headlamp:v0\.46\.\d+$")
        self.assertRegex(self.ssot["image"]["sidecars"]["kube_vip"], r"^ghcr\.io/kube-vip/kube-vip:v1\.3\.\d+$")
        cluster = self.ssot["ports"]["categories"]["cluster"]
        self.assertEqual(cluster["members"][3], "headlamp")
        self.assertEqual(cluster["pinned"], {"k3s_etcd": 2379, "k3s_etcd_peer": 2380, "k3s_vxlan": 8472, "k3s_kubelet": 10250})
        self.assertEqual(self.ssot["ports"]["headlamp"], 8480)
        self.assertNotIn("mios-k3s", self.ssot["containers"])
        # Pacemaker stays, marked for removal, until K3s HA is tested live (ADR-0032 D8); nothing bootstraps it.
        self.assertIn("pacemaker", self.ssot["packages"]["ha"]["pkgs"])
        self.assertNotIn("mios-ha-bootstrap.service", self.ssot.get("units", {}))
        self.assertEqual(self.ssot["blade"]["placement"]["vms"], "kubevirt")
        for gone in ("cluster", "fencing"):
            self.assertNotIn(gone, self.ssot["blade"])
        self.assertNotIn("ha", self.ssot["blade"]["planes"])
        self.assertEqual(self.ssot["blade"]["planes"]["orchestrator"]["owner"], "mini")
        self.assertEqual(self.ssot["blade"]["planes"]["orchestrator"]["wired_by"], "usr/lib/systemd/system/mios-k3s.service")
        self.assertEqual(self.ssot["blades"]["hazards"]["accepted"], [])
        # Both bound so mios-k3s can hand them to K3s without a pull at boot.
        core = self.ssot["build"]["bake"]["core"]
        for key in ("headlamp", "kube_vip"):
            self.assertIn(self.ssot["image"]["sidecars"][key], core)
        self.assertNotIn("k3s", self.ssot["image"]["sidecars"])

    def test_pod_zone_and_its_way_out_are_shipped(self):
        zone = ET.parse(ROOT / "usr/lib/firewalld/zones" / f"{self.ssot['k3s']['pod_zone']}.xml").getroot()
        self.assertIsNone(zone.get("target"))           # default: what is not opened is refused
        self.assertIsNotNone(zone.find("forward"))      # pods talk to each other
        self.assertEqual([e.tag for e in zone if e.tag in ("port", "service", "source")], [])   # mios-k3s fills it
        policy = ET.parse(ROOT / "usr/lib/firewalld/policies/mios-pods-out.xml").getroot()
        self.assertEqual((policy.get("target"), policy.find("ingress-zone").get("name"), policy.find("egress-zone").get("name")),
                         ("ACCEPT", self.ssot["k3s"]["pod_zone"], "ANY"))

    def test_ipset_file_carries_the_ssot_name(self):
        path = ROOT / "usr/lib/firewalld/ipsets" / f"{self.ssot['k3s']['ipset']}.xml"
        self.assertEqual(ET.parse(path).getroot().get("type"), "hash:ip")

    def test_every_part_has_a_switch(self):
        for part in K3S.parts(K3S.Paths(str(ROOT))):
            switch = self.ssot["k3s"]["parts"].get(part, f"k3s.{part}.enabled")
            self.assertTrue(switch.startswith("k3s."), part)

    def test_cockpit_page(self):
        page = ROOT / "usr/share/cockpit/mios-cluster"
        manifest = json.loads((page / "manifest.json").read_text())
        self.assertEqual(manifest["menu"]["index"]["label"], "Cluster")
        self.assertIn("frame-src", manifest["content-security-policy"])
        js = (page / "cluster.js").read_text()
        self.assertIn('cockpit.spawn(["/usr/libexec/mios/mios-k3s", "token", "--json"]', js)
        self.assertIn('superuser: "require"', js)
        html = (page / "index.html").read_text()
        for needle in ('src="../base1/cockpit.js"', 'id="copy-token"', 'id="frame-link"', "<iframe"):
            self.assertIn(needle, html)
        self.assertNotRegex(js + html, r":\d{4,5}\b")  # the Headlamp port comes from mios-k3s, not the page
        # Headlamp is plain HTTP on the loopback: Cockpit opened on the machine itself frames http://, not https://.
        self.assertIn("answer.loopback", js)
        self.assertNotRegex(js, r"\b127\.0\.0\.1\b")

    def test_fapolicyd_rule(self):
        rule = "allow perm=execute uid=0 : dir=/var/lib/rancher/k3s/data/"
        for rel in ("usr/share/mios/theme/templates/fapolicyd.rules.tmpl", "etc/fapolicyd/fapolicyd.rules"):
            lines = (ROOT / rel).read_text().splitlines()
            self.assertEqual(lines.count(rule), 1, rel)
            self.assertLess(lines.index(rule), next(i for i, l in enumerate(lines) if l.startswith("deny_audit")))

    def test_retired_files_are_gone(self):
        for rel in ("usr/lib/systemd/system/k3s.service", "usr/lib/systemd/system/mios-ha-bootstrap.service",
                    "usr/lib/systemd/system/mios-ha-node.target", "usr/share/containers/systemd/mios-k3s.container",
                    "usr/lib/greenboot/check/wanted.d/50-mios-ha-cluster.sh", "usr/share/mios/dropins/pcs-location-rules.pcs",
                    "usr/share/mios/vendored/k3s/k3s", "usr/share/mios/vendored/k3s/sha256sum-amd64.txt"):
            self.assertFalse((ROOT / rel).exists(), rel)

    def test_build_resolves_the_channel_and_verifies_the_checksum(self):
        script = (ROOT / "automation/36-ceph-k3s.sh").read_text()
        self.assertIn("${MIOS_K3S_CHANNEL_URL}/${MIOS_VERSIONS_K3S}", script)
        self.assertIn('"$_k3s_want" == "$_k3s_have"', script)
        self.assertNotIn("vendored/k3s/k3s", script)


if __name__ == "__main__":
    os.environ.setdefault("TMPDIR", tempfile.gettempdir())
    sys.exit(0 if unittest.main(exit=False, verbosity=1).result.wasSuccessful() else 1)
