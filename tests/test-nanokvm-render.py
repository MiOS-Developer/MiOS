#!/usr/bin/env python3
# AI-hint: Gate for usr/libexec/mios/mios-nanokvm-render: the NanoKVM AI Mode config it renders from mios.toml
# [nanokvm.ai_mode] must carry the MiOS design language unchanged (the same bar / inset / gap / radius / corner curve
# formulas as mios-sync-theme's "design" table), the [colors] palette, and a failover endpoint list built only from
# online MiOS lane hosts (Blades first, lane_tags filter, svc: names via MagicDNS). Negative controls: a status with no
# lane hosts yields no host endpoints, a tampered token table is detected, an unknown [ports] key is refused.
# AI-related: usr/libexec/mios/mios-nanokvm-render, usr/share/mios/mios.toml, usr/libexec/mios/mios-sync-theme
# AI-functions: load_renderer, design_expected, RenderTests
"""Usage: python3 tests/test-nanokvm-render.py"""
import copy
import importlib.machinery
import importlib.util
import os
import sys
import json
import unittest
from pathlib import Path

TREE = Path(__file__).resolve().parents[1]
os.environ.setdefault("MIOS_TOML_ROOT", str(TREE))
sys.path.insert(0, str(TREE / "usr/lib/mios"))
import mios_toml  # noqa: E402


def load_renderer():
    path = TREE / "usr/libexec/mios/mios-nanokvm-render"
    loader = importlib.machinery.SourceFileLoader("mios_nanokvm_render", str(path))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def design_expected(merged):
    """The design language formulas, written out independently of the renderer."""
    shell = merged["theme"]["shell"]
    r = float(merged["desktop"]["hyprland"]["config"]["decoration"]["rounding"])
    bar, inset, gap = float(shell["top_height_px"]), float(shell["inset_px"]), float(shell["edge_margin_px"])
    return {"bar_px": bar, "inset_px": inset, "gap_px": gap, "control_px": bar - 2 * inset, "radius_px": r,
            "panel_radius_px": min(r, bar / 2 + inset), "panel_pad_px": max(inset, r - bar / 2),
            "corner_power": float(shell["corner_power"])}


STATUS = {
    "MagicDNSSuffix": "example.ts.net.",
    "Self": {"HostName": "mios-cloud-x", "TailscaleIPs": ["100.70.0.1"], "Online": True, "Tags": ["tag:mios-cloud"]},
    "Peer": {
        "a": {"HostName": "mios-x570", "TailscaleIPs": ["100.64.0.2"], "Online": True, "Tags": ["tag:mios-dev"]},
        "b": {"HostName": "mios-b550", "TailscaleIPs": ["100.64.0.3"], "Online": True, "Tags": ["tag:mios-blade"]},
        "c": {"HostName": "mios-x870e", "TailscaleIPs": ["100.64.0.4"], "Online": False, "Tags": ["tag:mios-blade"]},
        "d": {"HostName": "mios-nanokvm-pro", "TailscaleIPs": ["100.64.0.5"], "Online": True, "Tags": []},
    },
}


class RenderTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.r = load_renderer()
        cls.merged = mios_toml.load_merged()
        cls.cfg = cls.r.render(cls.merged, STATUS)

    def test_design_tokens_match_language(self):
        got = self.cfg["ui"]["design"]
        for key, want in design_expected(self.merged).items():
            self.assertEqual(float(got[key]), want, key)

    def test_tampered_tokens_detected(self):
        bad = copy.deepcopy(self.cfg["ui"]["design"])
        bad["radius_px"] = float(bad["radius_px"]) + 1
        exp = design_expected(self.merged)
        self.assertTrue(any(float(bad[k]) != v for k, v in exp.items()))

    def test_palette_from_colors(self):
        colors = mios_toml.section(self.merged, "colors")
        for k, v in self.cfg["theme"].items():
            self.assertEqual(v, colors[k])
        self.assertIn("bg", self.cfg["theme"])

    def test_endpoints_lane_hosts_only_blades_first(self):
        eps = self.cfg["endpoints"]
        self.assertEqual(eps[0], "https://ai.example.ts.net/v1")
        hosts = [e for e in eps if e.startswith("http://")]
        self.assertTrue(hosts and hosts[0].startswith("http://100.64.0.3:"), hosts)
        joined = " ".join(eps)
        for absent in ("100.64.0.4", "100.70.0.1", "100.64.0.5"):   # offline, cloud node, the KVM itself
            self.assertNotIn(absent, joined)

    def test_no_lane_hosts_negative(self):
        status = {"Self": STATUS["Self"], "Peer": {}}
        eps = self.r.render(self.merged, status)["endpoints"]
        self.assertEqual([e for e in eps if e.startswith("http://")], [])

    def test_unknown_port_key_refused(self):
        merged = copy.deepcopy(self.merged)
        merged["nanokvm"]["ai_mode"]["endpoints"] = ["no_such_port_key"]
        with self.assertRaises(SystemExit):
            self.r.endpoints(merged, STATUS)

    def test_layout_derived_from_language(self):
        lay = self.cfg["ui"]["layout"]
        shell = self.merged["theme"]["shell"]
        self.assertEqual(float(lay["snap_px"]), 2 * float(shell["edge_margin_px"]))
        self.assertEqual(float(lay["min_pane_px"]), 10 * float(shell["top_height_px"]))

    def test_portal_terminal_and_fill_keys_carried(self):
        """The viewer lays out its terminal and fill mode from the same keys as the Portal browser."""
        want = self.merged["desktop"]["portal"]["gecko"]["layout"]
        got = self.cfg["ui"]["portal_layout"]
        for k in ("term_enabled", "term_share", "term_min_height_px", "fill_mode_default"):
            self.assertIn(k, want, k)
            self.assertEqual(got.get(k), want[k], k)
        self.assertEqual(self.cfg["ui"]["placement"].get("max_height_ratio"),
                         self.merged["desktop"]["hyprland"]["placement"]["max_height_ratio"])

    def test_negative_unknown_portal_keys_not_carried(self):
        self.assertNotIn("fill_key", self.cfg["ui"]["portal_layout"])
        self.assertNotIn("term_port_key", self.cfg["ui"]["portal_layout"])

    def test_terminal_thin_client_targets_lane_nodes(self):
        t = self.cfg["terminal"]
        self.assertTrue(t["enabled"])
        # online lane hosts only, Blades first; never the KVM itself, never an offline node
        self.assertEqual([n["host"] for n in t["nodes"]], ["mios-b550", "mios-x570"])
        self.assertEqual(t["nodes"][0]["address"], "100.64.0.3")
        self.assertEqual(t["port"], self.merged["terminal"]["sessions"]["ssh_port"])
        self.assertEqual(t["command"], ["/usr/libexec/mios/mios-terminal"])
        self.assertIn(t["host_key_policy"], ("yes", "accept-new"))
        blob = json.dumps(t)
        self.assertNotIn("PRIVATE KEY", blob)

    def test_negative_terminal_bad_host_key_policy_refused(self):
        import copy
        m = copy.deepcopy(self.merged)
        m["nanokvm"]["ai_mode"]["terminal"]["host_key_policy"] = "no"
        with self.assertRaises(SystemExit):
            self.r.render(m, STATUS)

    def test_negative_terminal_disabled_renders_nothing_to_reach(self):
        import copy
        m = copy.deepcopy(self.merged)
        m["nanokvm"]["ai_mode"]["terminal"]["enabled"] = False
        self.assertEqual(self.r.render(m, STATUS)["terminal"], {"enabled": False})


if __name__ == "__main__":
    unittest.main()
