#!/usr/bin/env python3
# AI-hint: task 3812 acceptance for [k3s.cluster] membership: a full fleet forms one etcd cluster, a two-Blade fleet runs one server, a fleet with one ineligible Blade never runs two, and a non-server disk class is refused as a server with and without a roster. Every class and count is read from mios.toml.
# AI-related: usr/libexec/mios/mios-k3s-cluster-config, usr/share/mios/mios.toml, usr/libexec/mios/test_mios_k3s_cluster_config.py
"""task 3812: k3s membership SSOT -- 3 Blades one etcd cluster, 2 one server, usb refused."""
import importlib.machinery, importlib.util, pathlib, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
L = importlib.machinery.SourceFileLoader("cc", str(ROOT / "usr/libexec/mios/mios-k3s-cluster-config"))
cc = importlib.util.module_from_spec(importlib.util.spec_from_loader("cc", L)); L.exec_module(cc)
C = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["k3s"]["cluster"]
FULL = C["servers"]
OK = C["server_storage"][0]
BAD = sorted(set(C["storage_classes"]) - set(C["server_storage"]))
INIT, SERVER = cc.SERVER_ROLES
AGENT = next(r for r in cc.ROLES if r and r not in cc.SERVER_ROLES)
FLEET = [f"blade{i}" for i in range(FULL)]


def vote(machines, storage=None):
    return cc.voters(machines, [], storage or {}, tuple(C["server_storage"]), C["unlisted_storage"], FULL)


def doc(machines, local, role, storage=None):
    return {"k3s": {"machines": machines, "machine_name": local,
                    "cluster": dict(C, role=role, storage=storage or {})}}


class T(unittest.TestCase):
    def test_ssot_policy(self):
        self.assertEqual(FULL % 2, 1, "an even etcd membership adds no fault tolerance")
        self.assertGreaterEqual(FULL, 3)
        self.assertTrue(BAD, "storage_classes must hold a class that cannot be a server")
        self.assertLessEqual(set(C["server_storage"]), set(C["storage_classes"]))
        self.assertIn(C["unlisted_storage"], C["storage_classes"])
        self.assertEqual(C["storage"], {}, "the vendor tier names no machine")
        cc.policy(C)

    def test_full_fleet_forms_one_etcd_cluster(self):
        self.assertEqual(vote(FLEET), FLEET)
        roles = [cc.cluster_section(doc(FLEET, m, INIT if m == FLEET[0] else SERVER))["role"] for m in FLEET]
        self.assertEqual(roles.count(INIT), 1, "exactly one machine inits the cluster")
        self.assertEqual(roles.count(SERVER), FULL - 1)

    def test_two_blades_one_server(self):
        self.assertEqual(vote(FLEET[:2]), FLEET[:1])
        self.assertEqual(cc.cluster_section(doc(FLEET[:2], FLEET[1], ""))["role"], AGENT)
        with self.assertRaisesRegex(cc.ConfigError, "fleet of 2 machines runs 1 server"):
            cc.cluster_section(doc(FLEET[:2], FLEET[1], SERVER))

    def test_full_fleet_with_one_ineligible_runs_one_server_never_two(self):
        for cls in BAD:
            got = vote(FLEET, {FLEET[0]: cls})
            self.assertEqual(got, FLEET[1:2], f"{FULL} machines with {FLEET[0]} on {cls} ran {got}: "
                             f"{FULL - 1} eligible must run one server, never {FULL - 1}")

    def test_voter_count_is_odd_for_every_shape(self):
        for size in range(1, 2 * FULL + 1):
            machines = [f"m{i}" for i in range(size)]
            for down in range(size):
                got = vote(machines, {m: BAD[0] for m in machines[:down]})
                self.assertEqual(len(got) % 2, 1, f"{size} machines, {down} ineligible ran {len(got)} servers")
                self.assertLessEqual(len(got), FULL)

    def test_non_server_class_is_not_a_voter(self):
        machines = FLEET + ["extra"]
        self.assertEqual(vote(machines, {machines[0]: BAD[0]}), machines[1:])

    def test_non_server_class_refused_with_roster(self):
        for cls in BAD:
            with self.assertRaisesRegex(cc.ConfigError, rf"b \({cls}\) refused as a server"):
                cc.cluster_section(doc(["a", "b"], "b", SERVER, {"b": cls}))
            self.assertEqual(cc.cluster_section(doc(["a", "b"], "b", "", {"b": cls}))["role"], AGENT)

    def test_non_server_class_refused_without_roster(self):
        for cls in BAD:
            for role in cc.SERVER_ROLES:
                with self.assertRaisesRegex(cc.ConfigError, rf"b \({cls}\) refused as a server"):
                    cc.cluster_section(doc([], "b", role, {"b": cls}))
        with self.assertRaisesRegex(cc.ConfigError, "machine_name is not set"):
            cc.cluster_section(doc([], "", SERVER, {"b": BAD[0]}))

    def test_server_class_accepted(self):
        self.assertEqual(cc.cluster_section(doc(["a", "b"], "a", INIT, {"a": OK}))["role"], INIT)
        self.assertEqual(cc.cluster_section(doc([], "a", SERVER, {"a": OK}))["role"], SERVER)
        self.assertEqual(cc.cluster_section(doc([], "", INIT))["role"], INIT)


if __name__ == "__main__":
    unittest.main()
