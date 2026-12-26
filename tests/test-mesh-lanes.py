#!/usr/bin/env python3
# AI-hint: mios-mesh-lanes gives a new machine the AI lanes of the owner's other MiOS machines, and of nobody else's.
# AI-related: usr/libexec/mios/mios-mesh-lanes, usr/share/mios/mios.toml [tailscale.ai_lanes]
"""No command runs and nothing is contacted: the tailnet status and the served models are fixtures."""

import importlib.machinery
import importlib.util
import pathlib
import json
import io
import contextlib
import os
import stat
import tempfile
import tomllib
import types
import unittest
from unittest import mock

ROOT = pathlib.Path(__file__).resolve().parents[1]
LOADER = importlib.machinery.SourceFileLoader("mesh_lanes", str(ROOT / "usr/libexec/mios/mios-mesh-lanes"))
lanes = importlib.util.module_from_spec(importlib.util.spec_from_loader("mesh_lanes", LOADER))
LOADER.exec_module(lanes)
import mios_fleet_peers as fleet


def peer(name, address, user=1, tags=None, tailnet="example.ts.net"):
    return {"DNSName": f"{name}.{tailnet}.", "HostName": name, "UserID": user, "Tags": tags, "TailscaleIPs": [address, "fd7a::1"]}


class TestMeshLanes(unittest.TestCase):
    def setUp(self):
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as handle:
            self.config = tomllib.load(handle)
        self.config["ports"] = {"cpu_node": 8510, "llm_heavy": 8520, "llm_light": 8500}
        self.status = {"Self": peer("mios-new", "100.64.0.1"), "Peer": {
            "a": peer("mios-x1", "100.64.0.2"),
            "b": peer("mios-x2", "100.64.0.3"),
            "phone": peer("pixel", "100.64.0.4"),
            "shared": peer("mios-stranger", "100.64.0.5", user=2),
            "tagged": peer("mios-cloud", "100.64.0.6", user=3, tags=["tag:other"])}}
        self.asked = []
        self.trusted_tags = fleet.approved_tags(self.config)

    def models(self, up):
        def ask(endpoint, _timeout):
            self.asked.append(endpoint)
            return up.get(endpoint, [])
        return ask

    def nodes(self, up, previous=None, others=()):
        text = lanes.render(self.config, self.status, previous or {}, set(others), self.models(up), trusted_tags=self.trusted_tags)
        return tomllib.loads(text).get("nodes", {})

    def test_the_lanes_of_the_owners_machines(self):
        nodes = self.nodes({"http://100.64.0.2:8520/v1": ["mios-heavy"], "http://100.64.0.3:8500/v1": ["lfm2:700m"]})
        self.assertEqual(sorted(nodes), ["mios-x1-heavy", "mios-x2-llamaswap"])
        self.assertEqual(nodes["mios-x1-heavy"], {
            "endpoint": "http://100.64.0.2:8520/v1", "model": "mios-heavy", "lane": "gpu", "api": "llamacpp",
            "blade": "mios-x1", "sub_lane": "mios-x1-heavy", "role": "research", "health_gate": True})
        # A lane that only passes its model on to another lane would be the same lane twice.
        self.assertEqual(self.nodes({"http://100.64.0.2:8500/v1": ["cpu-node/mios-agent-cpu", "nomic-embed-text"]}), {})

    def test_nobody_elses_machine_is_contacted(self):
        self.nodes({})
        self.assertEqual({url.split("/")[2].split(":")[0] for url in self.asked}, {"100.64.0.2", "100.64.0.3"})

    def test_machines_with_the_tags_of_mios_machines_know_each_other(self):
        """A Blade left out the MiOS-DEV machine: the two have different tags."""
        self.status["Self"]["Tags"] = ["tag:mios-blade"]
        self.status["Peer"].update(
            blade=peer("mios-x7", "100.64.0.7", user=9, tags=["tag:mios-blade"]),
            dev=peer("mios-x8", "100.64.0.8", user=9, tags=["tag:mios-dev"]),
            unknown=peer("mios-x9", "100.64.0.9", user=9, tags=["tag:mios"]),
            foreign=peer("mios-x10", "100.64.0.10", user=9, tags=["tag:mios-dev"], tailnet="stranger.ts.net"))
        self.nodes({})
        self.assertEqual({url.split("/")[2].split(":")[0] for url in self.asked if "100.64.0.2:" not in url and "100.64.0.3:" not in url},
                         {"100.64.0.7", "100.64.0.8"})
        # A machine whose own tag is not one of them asks no tagged machine, not even one with the same tag.
        self.asked.clear()
        self.status["Self"]["Tags"] = ["tag:other"]
        self.nodes({})
        self.assertNotIn("100.64.0.6", " ".join(self.asked))
        self.assertNotIn("100.64.0.8", " ".join(self.asked))
        self.assertEqual(self.asked, [], "an arbitrary shared tag does not establish ownership")

    def test_approved_cross_role_tags_and_full_alias(self):
        for own_tags in (["tag:mios-blade"], ["tag:mios-full"], ["tag:mios-dev"]):
            for peer_tags in (["tag:mios-blade"], ["tag:mios-full"], ["tag:mios-dev"]):
                self.status = {"Self": peer("mios-own", "100.64.0.1", user=0, tags=own_tags), "Peer": {
                    "x": peer("mios-peer", "100.64.0.2", user=0, tags=peer_tags)}}
                self.assertEqual(set(self.nodes({"http://100.64.0.2:8520/v1": ["mios-heavy"]})), {"mios-peer-heavy"})

    def test_a_machine_that_is_off_keeps_its_lanes_until_it_leaves(self):
        up = {"http://100.64.0.2:8520/v1": ["mios-heavy"]}
        first = self.nodes(up)
        self.assertEqual(self.nodes({}, previous=first), first)
        del self.status["Peer"]["a"]
        self.assertEqual(self.nodes({}, previous=first), {})

    def test_a_single_model_lane_of_another_tier_joins_with_its_own_model(self):
        cpu = next(port for port, node in lanes.lane_templates(self.config).values() if node["lane"] == "cpu"
                   and "/" not in node["model"] and node["model"] != self.config["ai"]["micro_model"])
        endpoint = f"http://100.64.0.2:{cpu}/v1"
        nodes = self.nodes({endpoint: ["another-tier-model"]})
        self.assertEqual(["another-tier-model"], [n["model"] for n in nodes.values() if n["endpoint"] == endpoint])

    def test_every_local_lane_the_tailnet_reaches_is_a_template_without_a_list(self):
        self.assertEqual([], self.config["tailscale"]["ai_lanes"]["nodes"], "the vendor list is derived")
        reachable = set(self.config["firewall"]["open_ports"])
        ports = {key: value for key, value in self.config["ports"].items()}
        expected = set()
        for name, node in self.config["nodes"].items():
            found = __import__("re").search(r":\$\{MIOS_PORTS_(\w+)\}/", str(node.get("endpoint", "")))
            if found and node.get("model") and found[1].lower() in reachable and found[1].lower() in ports:
                expected.add(name.removeprefix("local-"))
        self.assertEqual(expected, set(lanes.lane_templates(self.config)))
        self.assertTrue(expected, "at least one lane is reachable")
        # A lane whose port the tailnet firewall keeps closed is never probed on another machine.
        self.config["firewall"]["open_ports"] = []
        self.assertEqual({}, lanes.lane_templates(self.config))

    def test_a_lane_the_owner_wrote_down_is_left_to_that_file(self):
        self.assertEqual(self.nodes({"http://100.64.0.2:8520/v1": ["mios-heavy"]}, others=["http://100.64.0.2:8520/v1"]), {})

    def test_it_runs_on_every_machine(self):
        self.assertIn("enable mios-mesh-lanes.timer", (ROOT / "usr/lib/systemd/system-preset/90-mios.preset").read_text().splitlines())
        self.assertEqual(self.config["units"]["mios-mesh-lanes.service"]["Service"]["ExecStart"], "/usr/libexec/mios/mios-mesh-lanes")
        # The running agent pipe reads the new lanes without a restart.
        self.assertIn(lanes.OUT, (ROOT / "usr/lib/mios/agent-pipe/server.py").read_text())

    def test_unavailable_trusted_policy_probes_no_peers(self):
        with mock.patch("mios_toml.load_merged", return_value=self.config), \
                mock.patch.object(lanes, "load_policy", side_effect=ValueError("fixture")), \
                mock.patch.object(lanes, "tailnet_status") as status, \
                mock.patch.object(lanes.sys, "argv", ["mios-mesh-lanes"]), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(lanes.main(), 1)
            status.assert_not_called()


class FleetPolicyTests(unittest.TestCase):
    def setUp(self):
        self.config = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        self.tags = fleet.approved_tags(self.config)

    def test_only_existing_declared_owner_policy_role_tags_qualify(self):
        self.assertEqual(self.tags, {"tag:mios-blade", "tag:mios-full", "tag:mios-dev"})
        self.config["tailscale"]["services"]["host_tags"].append("tag:shared")
        self.assertNotIn("tag:shared", fleet.approved_tags(self.config))
        self.config["tailscale"]["services"]["tag_owners"].append("autogroup:member")
        self.assertEqual(fleet.approved_tags(self.config), set())

    def test_foreign_unknown_zero_and_mixed_identity_are_refused(self):
        for value in (0, "0", None, True, -1, "", "999999999999999999999"):
            self.assertFalse(fleet.eligible_peer({"UserID": value}, {"UserID": value}, self.tags), value)
        self.assertTrue(fleet.eligible_peer({"UserID": 7}, {"UserID": "7"}, self.tags))
        self.assertFalse(fleet.eligible_peer({"UserID": 7}, {"UserID": 8}, self.tags))
        for own, other in (({"UserID": 7}, {"UserID": 0, "Tags": ["tag:mios-dev"]}),
                           ({"UserID": 0, "Tags": ["tag:mios-blade"]}, {"UserID": 7}),
                           ({"UserID": 7, "Tags": ["tag:shared"]}, {"UserID": 7, "Tags": ["tag:shared"]}),
                           ({"UserID": 7, "Tags": ""}, {"UserID": 7})):
            self.assertFalse(fleet.eligible_peer(own, other, self.tags), (own, other))

    def test_observed_role_relationship_with_distinct_dummy_profile_ids(self):
        # The passive fleet receipt had equal B/lead device IDs and a different X570 profile ID.
        # Public fixtures retain that relationship with dummy IDs; none proves a human owner.
        nodes = [{"UserID": 101, "Tags": ["tag:mios-blade"]},
                 {"UserID": 101, "Tags": ["tag:mios-blade"]},
                 {"UserID": 202, "Tags": ["tag:mios-dev"]}]
        for own in nodes:
            for other in nodes:
                self.assertTrue(fleet.eligible_peer(own, other, self.tags))

    def test_canonical_protected_layers_ignore_operator_and_redirects(self):
        with tempfile.TemporaryDirectory(prefix="mios-fleet-policy-") as directory:
            root = pathlib.Path(directory)
            vendor = root / "usr/share/mios/mios.toml"
            vendor.parent.mkdir(parents=True)
            vendor.write_text((ROOT / "usr/share/mios/mios.toml").read_text())
            with mock.patch.object(fleet, "_OWNER_UID", os.getuid()), mock.patch.dict(os.environ, {
                    "MIOS_VENDOR_TOML": str(root / "foreign"), "MIOS_HOST_TOML": str(root / "foreign"),
                    "MIOS_USER_TOML": str(root / "foreign")}):
                self.assertEqual(fleet.load_policy(root), self.tags)
                host = root / "etc/mios/mios.d"
                host.mkdir(parents=True)
                (host / "90-policy.toml").write_text('[tailscale.services]\nhost_tags = ["tag:mios-full"]\n')
                self.assertEqual(fleet.load_policy(root), {"tag:mios-full"})
                (host / "91-policy.toml").write_text('[tailscale.services]\ntag_owners = ["autogroup:member"]\n')
                self.assertEqual(fleet.load_policy(root), set())

    def test_a_directory_of_the_group_root_is_protected(self):
        """/usr/share is root:root 775 on an installed machine."""
        def check(gid, mode=0o775):
            fleet._protected(types.SimpleNamespace(st_mode=stat.S_IFDIR | mode, st_uid=0, st_gid=gid, st_nlink=3), directory=True)
        check(0)
        with self.assertRaises(ValueError): check(1000)
        with self.assertRaises(ValueError): check(0, 0o777)

    def test_unsafe_policy_files_and_parents_are_refused(self):
        with tempfile.TemporaryDirectory(prefix="mios-fleet-policy-") as directory:
            root = pathlib.Path(directory)
            vendor = root / "usr/share/mios/mios.toml"
            vendor.parent.mkdir(parents=True)
            content = (ROOT / "usr/share/mios/mios.toml").read_bytes()
            vendor.write_bytes(content)
            with mock.patch.object(fleet, "_OWNER_UID", os.getuid()):
                vendor.chmod(0o666)
                with self.assertRaises(ValueError): fleet.load_policy(root)
                vendor.chmod(0o644)
                saved = vendor.with_name("saved")
                vendor.rename(saved)
                vendor.symlink_to(saved)
                with self.assertRaises(OSError): fleet.load_policy(root)
                vendor.unlink()
                os.mkfifo(vendor)
                with self.assertRaises(ValueError): fleet.load_policy(root)
                vendor.unlink()
                saved.rename(vendor)
                parent = vendor.parent
                parent.rename(parent.with_name("saved-parent"))
                parent.symlink_to(parent.with_name("saved-parent"), target_is_directory=True)
                with self.assertRaises(OSError): fleet.load_policy(root)


if __name__ == "__main__":
    unittest.main()
