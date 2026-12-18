#!/usr/bin/env python3
"""task_192: SSOT maps each RPC lane to a [nodes.*] and declares the coopmat2 probe."""
import re, sys, unittest
from pathlib import Path
try:
    import tomllib
except ImportError:  # pragma: no cover
    import tomli as tomllib

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"


def load(text=None):
    return tomllib.loads(text if text is not None else TOML.read_text(encoding="utf-8"))


def problems(cfg):
    out = []
    dist = cfg.get("llamacpp", {}).get("distributed", {})
    workers = dist.get("rpc_workers", {})
    if not workers:
        return ["no [llamacpp.distributed.rpc_workers]"]
    nodes = cfg.get("nodes", {})
    ports = cfg.get("ports", {})
    for lane, w in workers.items():
        if w.get("node") and w["node"] not in nodes:
            out.append(f"{lane}: unknown node {w['node']}")
        if w.get("port_key") and w["port_key"] not in ports:
            out.append(f"{lane}: unknown port key {w['port_key']}")
        if w.get("backend") not in ("vulkan", "cuda", "cpu"):
            out.append(f"{lane}: bad backend")
    vk = dist.get("vulkan", {})
    if vk.get("coopmat_mode") not in ("disabled", "probe", "enabled"):
        out.append("bad coopmat_mode")
    if "VK_KHR_cooperative_matrix" not in vk.get("probe_extensions", []):
        out.append("coopmat probe lacks VK_KHR_cooperative_matrix")
    return out


class Rpc(unittest.TestCase):
    def setUp(self):
        self.cfg = load()

    def test_ssot_valid(self):
        self.assertEqual(problems(self.cfg), [])

    def test_covers_all_lane_kinds(self):
        w = self.cfg["llamacpp"]["distributed"]["rpc_workers"]
        for lane in ("igpu", "dgpu", "cpu", "phone", "cluster"):
            self.assertIn(lane, w)

    def test_igpu_maps_to_rpc_port(self):
        w = self.cfg["llamacpp"]["distributed"]["rpc_workers"]["igpu"]
        self.assertEqual(w["port_key"], "rpc_igpu")
        self.assertIn(w["node"], self.cfg["nodes"])

    def test_logical_endpoint_is_single(self):
        self.assertIn("local-distributed", self.cfg["nodes"])

    def test_negative_unknown_node(self):
        cfg = load()
        cfg["llamacpp"]["distributed"]["rpc_workers"]["igpu"]["node"] = "nope"
        self.assertTrue(problems(cfg))

    def test_negative_missing_probe(self):
        cfg = load()
        cfg["llamacpp"]["distributed"]["vulkan"]["probe_extensions"] = []
        self.assertTrue(problems(cfg))

    def test_negative_no_workers(self):
        self.assertTrue(problems({"llamacpp": {"distributed": {}}}))


if __name__ == "__main__":
    unittest.main()
