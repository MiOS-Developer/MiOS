#!/usr/bin/env python3
"""task 3812: k3s membership SSOT -- 3 Blades one etcd cluster, 2 one server, usb refused."""
import importlib.machinery, importlib.util, pathlib, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
L = importlib.machinery.SourceFileLoader("cc", str(ROOT / "usr/libexec/mios/mios-k3s-cluster-config"))
cc = importlib.util.module_from_spec(importlib.util.spec_from_loader("cc", L)); L.exec_module(cc)
TOML = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


def doc(machines, local, role, storage=None):
    return {"k3s": {"machines": machines, "machine_name": local,
                    "cluster": {"role": role, "storage": storage or {}}}}


class T(unittest.TestCase):
    def test_ssot_keys(self):
        c = TOML["k3s"]["cluster"]
        self.assertEqual(c["server_storage"], ["nvme", "ssd"])
        self.assertEqual(c["storage"], {})

    def test_three_blades_three_servers(self):
        self.assertEqual(cc.voters(["a", "b", "c"], []), ["a", "b", "c"])

    def test_two_blades_one_server(self):
        self.assertEqual(cc.voters(["a", "b"], []), ["a"])

    def test_usb_not_a_voter(self):
        self.assertEqual(cc.voters(["a", "b", "c", "d"], [], {"a": "usb-storage"}), ["b", "c", "d"])

    def test_usb_server_role_refused(self):
        with self.assertRaisesRegex(cc.ConfigError, "refused as a server"):
            cc.cluster_section(doc(["a", "b"], "b", "server", {"b": "usb-storage"}))

    def test_usb_becomes_agent(self):
        s = cc.cluster_section(doc(["a", "b"], "b", "", {"b": "usb-storage"}))
        self.assertEqual(s["role"], "agent")

    def test_ssd_server_ok(self):
        s = cc.cluster_section(doc(["a", "b"], "a", "server-init", {"a": "ssd"}))
        self.assertEqual(s["role"], "server-init")


if __name__ == "__main__":
    unittest.main()
