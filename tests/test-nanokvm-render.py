#!/usr/bin/env python3
# AI-hint: Gate for usr/libexec/mios/mios-nanokvm-render: the NanoKVM AI Mode config it renders from mios.toml
# [nanokvm.ai_mode] must carry the MiOS design language unchanged (the same bar / inset / gap / radius / corner curve
# formulas as mios-sync-theme's "design" table), the [colors] palette, and a failover endpoint list built only from
# online MiOS lane hosts (Blades first, lane_tags filter, svc: names via MagicDNS). Negative controls: a status with no
# lane hosts yields no host endpoints, a tampered token table is detected, an unknown [ports] key is refused.
# AI-related: usr/libexec/mios/mios-nanokvm-render, usr/share/mios/mios.toml, usr/libexec/mios/mios-sync-theme
# AI-functions: render, toml_text, design_expected, panel_glass_expected, RenderTests
"""Usage: python3 tests/test-nanokvm-render.py"""
import copy
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TREE = Path(__file__).resolve().parents[1]
os.environ.setdefault("MIOS_TOML_ROOT", str(TREE))
sys.path.insert(0, str(TREE / "usr/lib/mios"))
import mios_toml  # noqa: E402


RENDER = [str(TREE / "tools/lib/miosd.sh"), "mios-nanokvm-render"]


def setUpModule():
    probe = subprocess.run([*RENDER, "--help"], capture_output=True, text=True)
    if probe.returncode == 127:
        raise unittest.SkipTest(probe.stderr.strip())


class Refused(Exception):
    """The renderer exited with an error; the text is what it wrote to stderr."""


def toml_text(value):
    """`value` as an inline TOML value."""
    if isinstance(value, dict):
        return "{" + ", ".join(f"{json.dumps(k, ensure_ascii=False)} = {toml_text(v)}" for k, v in value.items()) + "}"
    if isinstance(value, list):
        return "[" + ", ".join(map(toml_text, value)) + "]"
    return json.dumps(value, ensure_ascii=False)


def render(merged, status):
    """The config the renderer prints when `merged` is its whole SSOT and `status` the tailnet view."""
    with tempfile.TemporaryDirectory(prefix="mios-nanokvm-test-") as tmp:
        ssot, view = Path(tmp, "mios.toml"), Path(tmp, "status.json")
        ssot.write_text("".join(f"{json.dumps(k)} = {toml_text(v)}\n" for k, v in merged.items()), encoding="utf-8")
        view.write_text(json.dumps(status), encoding="utf-8")
        absent = {f"MIOS_{layer}": str(Path(tmp, "absent", layer))
                  for layer in ("VENDOR_TOML_D", "HOST_TOML", "HOST_TOML_D", "USER_TOML", "USER_TOML_D")}
        done = subprocess.run([*RENDER, "--status", str(view)], capture_output=True, text=True, timeout=60,
                              env={**os.environ, **absent, "MIOS_VENDOR_TOML": str(ssot)})
    if done.returncode:
        raise Refused(done.stderr)
    return json.loads(done.stdout)


def design_expected(merged):
    """The design language formulas, written out independently of the renderer."""
    shell = merged["theme"]["shell"]
    r = float(merged["desktop"]["hyprland"]["config"]["decoration"]["rounding"])
    bar, inset, gap = float(shell["top_height_px"]), float(shell["inset_px"]), float(shell["edge_margin_px"])
    return {"bar_px": bar, "inset_px": inset, "gap_px": gap, "control_px": bar - 2 * inset, "radius_px": r,
            "panel_radius_px": min(r, bar / 2 + inset), "panel_pad_px": max(inset, r - bar / 2),
            "corner_power": float(shell["corner_power"])}


def panel_glass_expected(merged):
    """The Portal's panel glass (miosPanelSheet / miosEdgeLight in portal-autoconfig.cfg.tmpl), written out from mios.toml
    independently of the renderer."""
    hypr = merged["desktop"]["hyprland"]
    deco = hypr["config"]["decoration"]
    mios = hypr["hyprglass"]["presets"]["mios"]
    look = mios[hypr["hyprglass"]["config"]["default_theme"]]
    size = float(deco["blur"]["size"])
    rng = float(deco["shadow"]["range"])
    colour = deco["shadow"]["color_inactive"]
    return {"rounding_px": float(deco["rounding"]),
            # hyprglass' frost as one gaussian: sigma 4 x blur_strength x sqrt(blur_iterations) device px (the Portal's
            # miosPanelSheet blur, mios-gen's pill_blur_sigma)
            "blur_px": 4 * float(mios["blur_strength"]) * float(mios["blur_iterations"]) ** 0.5,
            "page_blur_px": size * float(mios["blur_iterations"]),
            # the preset's tint and bevel light in the desktop's glass theme, colours named in [colors]
            "tint_color": merged["colors"][look["palette_tint"]], "tint_pct": 100 * float(look["tint_alpha"]),
            "bevel_color": merged["colors"][look["palette_bevel"]], "bevel_alpha": float(look["bevel_alpha"]),
            "shadow_color": "#" + colour[len("rgba("):-1], "shadow_spread_px": 0.28 * rng, "shadow_blur_px": 0.56 * rng,
            "bevel_size_px": float(mios["bevel_size"]), "bevel_strength": float(mios["bevel_strength"]),
            "bevel_shadow": float(mios["bevel_shadow"]), "bevel_angle": float(mios["bevel_angle"]),
            "specular_angle": float(mios["specular_angle"]), "edge_pass": float(hypr["hyprglass"]["config"]["edge_pass"])}


def _edid_modes(blob: bytes) -> set[tuple[int, int, int]]:
    """Preferred and CEA detailed timings as (width, height, refresh rounded to Hz)."""
    modes: set[tuple[int, int, int]] = set()

    def dtd(off: int) -> None:
        if off + 18 > len(blob):
            return
        clock = blob[off] | (blob[off + 1] << 8)
        if clock == 0:
            return
        ha = blob[off + 2] | ((blob[off + 4] & 0xF0) << 4)
        hbl = blob[off + 3] | ((blob[off + 4] & 0x0F) << 8)
        va = blob[off + 5] | ((blob[off + 7] & 0xF0) << 4)
        vbl = blob[off + 6] | ((blob[off + 7] & 0x0F) << 8)
        if ha and va and (ha + hbl) and (va + vbl):
            hz = round(clock * 10000 / ((ha + hbl) * (va + vbl)))
            modes.add((ha, va, hz))

    dtd(54)
    if len(blob) >= 256 and blob[126] >= 1 and blob[128] == 0x02:
        dtd_off = blob[130]
        i = 132
        end = 128 + dtd_off if dtd_off >= 4 else 255
        while i + 18 <= min(end, 256):
            dtd(i)
            i += 18
        i = 128 + (dtd_off if dtd_off >= 4 else 4)
        while i + 18 <= 255:
            dtd(i)
            i += 18
    return modes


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
        cls.merged = mios_toml.load_merged()
        cls.cfg = render(cls.merged, STATUS)

    def test_design_tokens_match_language(self):
        got = self.cfg["ui"]["design"]
        for key, want in design_expected(self.merged).items():
            self.assertEqual(float(got[key]), want, key)

    def test_tampered_tokens_detected(self):
        bad = copy.deepcopy(self.cfg["ui"]["design"])
        bad["radius_px"] = float(bad["radius_px"]) + 1
        exp = design_expected(self.merged)
        self.assertTrue(any(float(bad[k]) != v for k, v in exp.items()))

    def test_effort_and_access_tiers_from_the_ssot(self):
        mode = mios_toml.section(self.merged, "nanokvm.ai_mode")
        self.assertEqual(self.cfg["ask_tool_rounds"], {k: int(v) for k, v in mode["ask_tool_rounds"].items()})
        self.assertEqual(self.cfg["effort_round_scale"]["high"], float(mode["effort_round_scale"]["high"]))
        self.assertEqual((self.cfg["access"], self.cfg["effort"]), (mode["access"], mode["effort"]))

    def test_negative_bad_effort_tiers_refused(self):
        bad = copy.deepcopy(self.merged)
        mios_toml.section(bad, "nanokvm.ai_mode")["ask_tool_rounds"] = {"low": 6, "high": 0}
        with self.assertRaisesRegex(Refused, r"ask_tool_rounds"):
            render(bad, STATUS)
        bad = copy.deepcopy(self.merged)
        mios_toml.section(bad, "nanokvm.ai_mode")["access"] = "root"
        self.assertNotIn("access", render(bad, STATUS))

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
        eps = render(self.merged, status)["endpoints"]
        self.assertEqual([e for e in eps if e.startswith("http://")], [])

    def test_unknown_port_key_refused(self):
        merged = copy.deepcopy(self.merged)
        merged["nanokvm"]["ai_mode"]["endpoints"] = ["no_such_port_key"]
        with self.assertRaisesRegex(Refused, r"no_such_port_key"):
            render(merged, STATUS)

    def test_layout_derived_from_language(self):
        lay = self.cfg["ui"]["layout"]
        shell = self.merged["theme"]["shell"]
        self.assertEqual(float(lay["snap_px"]), 2 * float(shell["edge_margin_px"]))
        self.assertEqual(float(lay["min_pane_px"]), 10 * float(shell["top_height_px"]))

    def test_portal_terminal_and_fill_keys_carried(self):
        """The viewer lays out its terminal and fill mode from the same keys as the Portal browser."""
        want = self.merged["desktop"]["portal"]["gecko"]["layout"]
        got = self.cfg["ui"]["portal_layout"]
        for k in ("term_enabled", "term_share", "term_min_height_px", "fill_mode_default", "panel_resizable"):
            self.assertIn(k, want, k)
            self.assertEqual(got.get(k), want[k], k)
        self.assertEqual(self.cfg["ui"]["placement"].get("max_height_ratio"),
                         self.merged["desktop"]["hyprland"]["placement"]["max_height_ratio"])

    def test_negative_unknown_portal_keys_not_carried(self):
        self.assertNotIn("fill_key", self.cfg["ui"]["portal_layout"])
        self.assertNotIn("term_port_key", self.cfg["ui"]["portal_layout"])

    def test_panel_glass_is_the_portals(self):
        """The viewer's panels are drawn with the Portal's window glass: blur, light ring, shadow and rounding."""
        got = self.cfg["ui"]["panel_glass"]
        for key, want in panel_glass_expected(self.merged).items():
            if isinstance(want, str):
                self.assertEqual(got[key], want, key)
            else:
                self.assertAlmostEqual(float(got[key]), want, places=6, msg=key)
        self.assertRegex(got["shadow_color"], r"^#[0-9A-Fa-f]{8}$")

    def test_panel_blur_is_the_portals_formula(self):
        """The Portal's panels frost with hyprglass' sigma (miosPanelSheet); the viewer's blur_px is that same number, so
        the two cannot drift apart: the template must still compute 4 x blur_strength x sqrt(blur_iterations)."""
        tmpl = (TREE / "usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl").read_text()
        self.assertIn("const blur = `calc(${4 * @MIOS:desktop.hyprland.hyprglass.presets.mios.blur_strength@ *\n"
                      "    Math.sqrt(@MIOS:desktop.hyprland.hyprglass.presets.mios.blur_iterations@)} * var(--mios-device-px, 1px))`;",
                      tmpl)
        mios = self.merged["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]
        self.assertAlmostEqual(float(self.cfg["ui"]["panel_glass"]["blur_px"]),
                               4 * float(mios["blur_strength"]) * float(mios["blur_iterations"]) ** 0.5, places=6)

    def test_negative_panel_glass_follows_the_ssot(self):
        """A changed preset changes the rendered glass (the values are read, not fixed)."""
        m = copy.deepcopy(self.merged)
        m["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]["blur_strength"] = 0.5
        m["desktop"]["hyprland"]["config"]["decoration"]["shadow"]["color_inactive"] = "rgba(11223344)"
        got = render(m, STATUS)["ui"]["panel_glass"]
        self.assertAlmostEqual(float(got["blur_px"]), panel_glass_expected(m)["blur_px"], places=6)
        self.assertNotAlmostEqual(float(got["blur_px"]), float(self.cfg["ui"]["panel_glass"]["blur_px"]), places=6)
        self.assertEqual(got["shadow_color"], "#11223344")

    def test_agent_glow_from_theme_palette(self):
        """The agent frame glow: palette keys resolved in [colors], timing from the captured-dock glow."""
        got = self.cfg["ui"]["agent_glow"]
        colors = self.merged["colors"]
        want = [colors[k] for k in self.merged["nanokvm"]["ai_mode"]["agent_glow"]["palette"]]
        self.assertEqual(got["colors"], want)
        dock = self.merged["desktop"]["dock"]["capture"]["border_glow"]
        self.assertEqual(float(got["width_px"]), float(dock["width_px"]))
        self.assertEqual(got["period_ms"], int(dock["period_ms"]))
        self.assertEqual(float(got["bloom_px"]), 3 * float(dock["width_px"]))
        self.assertTrue(got["enabled"])

    def test_negative_agent_glow_follows_the_theme(self):
        """A recoloured theme recolours the glow; an unknown palette key is refused."""
        m = copy.deepcopy(self.merged)
        m["colors"]["cursor"] = "#00FF00"
        m["desktop"]["dock"]["capture"]["border_glow"]["period_ms"] = 900
        got = render(m, STATUS)["ui"]["agent_glow"]
        self.assertEqual(got["colors"][0], "#00FF00")
        self.assertEqual(got["period_ms"], 900)
        m["nanokvm"]["ai_mode"]["agent_glow"]["palette"] = ["cursor", "no_such_colour"]
        with self.assertRaisesRegex(Refused, r"no_such_colour"):
            render(m, STATUS)

    def test_portal_glass_is_the_portals_own_stylesheet(self):
        """The viewer loads the Portal's /portal/glass.css over svc:portal, so its overlays draw the Portal glass."""
        self.assertEqual(self.merged["nanokvm"]["ai_mode"]["portal_glass"], "svc:portal/portal/glass.css")
        self.assertEqual(self.cfg["ui"]["portal_glass_css"], "https://portal.example.ts.net/portal/glass.css")

    def test_negative_portal_glass_off_unknown_or_no_tailnet(self):
        """"" or no MagicDNS view leaves the key out (the viewer keeps its own glass); a plain-http URL is refused."""
        m = copy.deepcopy(self.merged)
        m["nanokvm"]["ai_mode"]["portal_glass"] = ""
        self.assertNotIn("portal_glass_css", render(m, STATUS)["ui"])
        m["nanokvm"]["ai_mode"]["portal_glass"] = "svc:portal/portal/glass.css"
        self.assertNotIn("portal_glass_css", render(m, dict(STATUS, MagicDNSSuffix=""))["ui"])
        m["nanokvm"]["ai_mode"]["portal_glass"] = "http://100.64.0.3:8700/portal/glass.css"
        with self.assertRaisesRegex(Refused, r"portal_glass"):
            render(m, STATUS)

    def test_terminal_shipped_nodes_are_b550_only(self):
        # X570 MiOS-DEV has no mesh sshd for mios-editor yet, so the SSOT names b550 alone
        self.assertEqual(self.merged["nanokvm"]["ai_mode"]["terminal"]["nodes"], ["mios-b550"])
        self.assertEqual([n["host"] for n in self.cfg["terminal"]["nodes"]], ["mios-b550"])

    def test_terminal_thin_client_targets_lane_nodes(self):
        m = copy.deepcopy(self.merged)
        m["nanokvm"]["ai_mode"]["terminal"]["nodes"] = []  # empty = auto-pick online lane hosts
        t = render(m, STATUS)["terminal"]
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
        m = copy.deepcopy(self.merged)
        m["nanokvm"]["ai_mode"]["terminal"]["host_key_policy"] = "no"
        with self.assertRaisesRegex(Refused, r"host_key_policy"):
            render(m, STATUS)

    def test_mcp_servers_svc_address_becomes_the_tailnet_gateway(self):
        servers = self.cfg["mcp_servers"]
        self.assertEqual(servers[0]["name"], "mios")
        suffix = STATUS["MagicDNSSuffix"].strip(".")
        self.assertEqual(servers[0]["url"], f"https://ai.{suffix}/mcp")
        self.assertEqual(servers[0]["auth"], "portal")
        self.assertEqual(servers[1]["name"], "computer")
        self.assertEqual(servers[1]["url"], f"https://ai.{suffix}/mcp/computer")

    def test_negative_mcp_server_without_table_or_bad_address_refused(self):
        m = copy.deepcopy(self.merged)
        m["nanokvm"]["ai_mode"]["mcp"]["servers"] = ["ghost"]
        with self.assertRaisesRegex(Refused, r"ghost"):
            render(m, STATUS)
        m = copy.deepcopy(self.merged)
        m["nanokvm"]["ai_mode"]["mcp"]["mios"]["address"] = "http://plain/mcp"
        with self.assertRaisesRegex(Refused, r"mcp\.mios"):
            render(m, STATUS)

    def test_negative_mcp_svc_without_tailnet_view_is_left_out(self):
        self.assertEqual(render(self.merged, {})["mcp_servers"], [])

    def test_negative_terminal_disabled_renders_nothing_to_reach(self):
        m = copy.deepcopy(self.merged)
        m["nanokvm"]["ai_mode"]["terminal"]["enabled"] = False
        self.assertEqual(render(m, STATUS)["terminal"], {"enabled": False})

    def test_hdmi_capture_edids_prefer_1080p60_or_1440p60(self):
        hdmi = mios_toml.vendor_tree(str(TREE))["nanokvm"]["hdmi"]
        self.assertEqual(hdmi["capture_modes"], ["1920x1080@60", "2560x1440@60"])
        self.assertEqual(hdmi["video_modes"], ["direct", "h264", "mjpeg", "webrtc"])
        self.assertEqual(hdmi["passthrough_vrr"], 0)
        fixtures = TREE / "tests/fixtures/nanokvm/edid"
        want = {
            "mios-kvm-fw-1080p60.bin": {(1920, 1080, 60)},
            "nanokvm-pro-1920x1080-60.bin": {(1920, 1080, 60)},
            "nanokvm-pro-2560x1440-60.bin": {(2560, 1440, 60)},
        }
        for name, modes in want.items():
            blob = (fixtures / name).read_bytes()
            self.assertGreaterEqual(len(blob), 128, name)
            self.assertEqual(blob[:8], b"\x00\xff\xff\xff\xff\xff\xff\x00", name)
            got = _edid_modes(blob)
            for mode in modes:
                self.assertIn(mode, got, f"{name} missing {mode}: {sorted(got)}")
            self.assertFalse(any(h >= 120 and w == 2560 for w, hgt, h in got), f"{name} must not advertise 1440p120+")

    def test_negative_1440p144_is_not_a_capture_mode(self):
        modes = mios_toml.vendor_tree(str(TREE))["nanokvm"]["hdmi"]["capture_modes"]
        self.assertNotIn("2560x1440@144", modes)
        self.assertNotIn("3840x2160@60", modes)


if __name__ == "__main__":
    unittest.main()
