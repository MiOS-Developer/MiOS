#!/usr/bin/env python3
# AI-hint: Checks the built hyprglass and hyprbars plugins and the edge light's pixels; the patches and settings are checked in mios-tests (glass.rs).
#   Plugins: an installed hyprglass.so / hyprbars.so, or the staged build MIOS_HYPRGLASS_SO / MIOS_HYPRBARS_SO names.
#   Pixels: MIOS_GLASS_NEST_SIG + MIOS_GLASS_NEST_WL, a nested test compositor with its own windows, never the live desktop.
# AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/glass.rs, usr/share/mios/hyprland/patches/hyprglass-mios-glass.patch, usr/share/mios/hyprland/patches/hyprbars-mios-overlay-tab.patch
"""Built glass plugins and the edge light on screen."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import time
import unittest


def shaped_coverage_violations(shader: str) -> list[str]:
    """Normal window masks must not clip the control tab's shoulder/tail."""
    errors = []
    if "if (shapeMode == 0 && hasMask)" not in shader:
        errors.append("normal window mask is applied to shaped controls")
    if "if (shapeMode == 0 && cornerSdf > 0.0) discard;" not in shader:
        errors.append("normal window outline clips shaped control coverage")
    return errors


def plugin(name: str) -> str | None:
    env = os.environ.get(f"MIOS_{name.upper()}_SO")
    if env:
        return env
    p = f"/usr/lib64/mios/{name}.so"
    return p if os.path.isfile(p) else None


class BuiltPlugins(unittest.TestCase):
    """Runs by default wherever the plugins are installed (or MIOS_HYPRGLASS_SO / MIOS_HYPRBARS_SO name a build)."""

    def strings(self, path: str) -> str:
        with open(path, "rb") as f:
            return f.read().decode("latin-1")

    def test_hyprglass_registers_the_edge_pass_and_exports_the_shape_call(self):
        path = plugin("hyprglass")
        if not path:
            self.skipTest("no hyprglass.so built or installed")
        blob = self.strings(path)
        for needle in ("plugin:hyprglass:edge_pass", "plugin:hyprglass:edge_pass_width", "mios_hyprglass_draw_shape_v1", "HyprGlassEdge", "plugin:hyprglass:fade_gamma"):
            self.assertTrue(needle in blob, f"{path} lacks {needle}: not built from the MiOS hyprglass patches")

    def test_compiled_shaped_controls_keep_reference_coverage(self):
        path = plugin("hyprglass")
        if not path:
            self.skipTest("no hyprglass.so built or installed")
        shaders = [value for value in self.strings(path).split("\\0")
                   if "void main()" in value and "float tabLight" in value]
        self.assertEqual(len(shaders), 1, "expected the complete optical shader literal")
        self.assertEqual(shaped_coverage_violations(shaders[0]), [])

    def test_hyprbars_resolves_hyprglass(self):
        path = plugin("hyprbars")
        if not path:
            self.skipTest("no hyprbars.so built or installed")
        blob = self.strings(path)
        for needle in ("plugin:hyprbars:glass_plugin", "plugin:hyprbars:button_glass", "mios_hyprglass_draw_shape_v1", "hyprbars:mobile"):
            self.assertTrue(needle in blob, f"{path} lacks {needle}: not built from the MiOS hyprbars patch")


def lum(p) -> float:
    return 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]


def delta(a, b) -> float:
    """Largest per-channel change: the light is additive/mixed, so a light window shows it in some channel too."""
    return max(abs(x - y) for x, y in zip(a, b))


@unittest.skipUnless(os.environ.get("MIOS_GLASS_NEST_SIG") and os.environ.get("MIOS_GLASS_NEST_WL") and shutil.which("grim"),
                     "pixel check needs a nested test compositor (MIOS_GLASS_NEST_SIG / MIOS_GLASS_NEST_WL) and grim")
class EdgePixels(unittest.TestCase):
    """Against a NESTED compositor only: its own test windows, its own outputs."""

    sig = os.environ.get("MIOS_GLASS_NEST_SIG", "")
    wl = os.environ.get("MIOS_GLASS_NEST_WL", "")

    def hypr(self, *args: str) -> str:
        return subprocess.run(["hyprctl", "-i", self.sig, *args], check=True, capture_output=True, text=True, timeout=10).stdout

    def shot(self, output: str, path: str) -> None:
        subprocess.run(["grim", "-o", output, path], check=True, env=dict(os.environ, WAYLAND_DISPLAY=self.wl), timeout=20)

    def edge(self, gain: float) -> None:
        self.hypr("eval", f"hl.plugin.hyprglass.config({{edge_pass = {gain}}})")
        time.sleep(1.2)

    def measure(self, tmp: str, tag: str):
        from PIL import Image  # noqa: PLC0415
        mons = {m["name"]: m for m in json.loads(self.hypr("monitors", "-j"))}
        clients = [c for c in json.loads(self.hypr("clients", "-j")) if c["mapped"] and not c["hidden"]]
        shots = {}
        for name, m in mons.items():
            if name.startswith("HEADLESS-"):
                shots[name] = os.path.join(tmp, f"{tag}-{name}.png")
                self.shot(name, shots[name])
        result = {}
        for c in clients:
            m = next((m for m in mons.values() if m["id"] == c["monitor"]), None)
            if not m or m["name"] not in shots or c["workspace"]["id"] != m["activeWorkspace"]["id"]:
                continue
            im = Image.open(shots[m["name"]]).convert("RGB")
            s = m["scale"]
            x0, y0 = (c["at"][0] - m["x"]) * s, (c["at"][1] - m["y"]) * s
            w, h = c["size"][0] * s, c["size"][1] * s
            others = [o for o in clients if o is not c and o["monitor"] == c["monitor"]]

            def free(px, py):
                gx, gy = m["x"] + px / s, m["y"] + py / s
                return not any(o["at"][0] <= gx <= o["at"][0] + o["size"][0] and o["at"][1] <= gy <= o["at"][1] + o["size"][1] for o in others)
            pts = [(int(x0 + w * f), int(y0 + d)) for f in (0.3, 0.45, 0.6, 0.75) for d in (2, 3, 4)]
            pts += [(int(x0 + d), int(y0 + h * f)) for f in (0.4, 0.55, 0.7) for d in (2, 3, 4)]
            inner = [(int(x0 + w * fx), int(y0 + h * fy)) for fx in (0.35, 0.5, 0.65) for fy in (0.45, 0.6)]
            pts = [p for p in pts if free(*p)]
            inner = [p for p in inner if free(*p)]
            result[c["address"]] = (c["class"] or c["title"], [im.getpixel(p) for p in pts], [im.getpixel(p) for p in inner])
        return result

    def test_every_visible_window_shows_the_edge_light(self):
        with tempfile.TemporaryDirectory() as tmp:
            try:
                self.edge(0)
                off = self.measure(tmp, "off")
                self.edge(1.0)
                on = self.measure(tmp, "on")
            finally:
                self.edge(1.0)
            self.assertGreaterEqual(len(on), 3, f"too few windows to judge: {on}")
            report, missing = [], []
            for addr, (name, edge_on, inner_on) in on.items():
                _, edge_off, inner_off = off[addr]
                gain = max((delta(a, b) for a, b in zip(edge_on, edge_off)), default=0.0)
                lift = max((lum(a) - lum(b) for a, b in zip(edge_on, edge_off)), default=0.0)
                drift = max((delta(a, b) for a, b in zip(inner_on, inner_off)), default=0.0)
                report.append(f"{name}: edge max-channel +{gain:.0f} luminance +{lift:.1f} interior {drift:.0f}")
                if gain < 4.0:
                    missing.append(name)
                self.assertLess(drift, 3.0, f"{name}: the edge pass reached the content: {report}")
            self.assertEqual(missing, [], "windows without the edge light: " + "; ".join(report))
            print("\n" + "\n".join(report))

    def test_negative_control_an_excluded_window_is_caught(self):
        clients = [c for c in json.loads(self.hypr("clients", "-j")) if c["mapped"] and c["floating"]]
        self.assertTrue(clients)
        victim = clients[0]["address"]
        with tempfile.TemporaryDirectory() as tmp:
            try:
                self.hypr("dispatch", f'hl.dsp.window.tag({{tag = "+hyprglass_disabled", window = "address:{victim}"}})')
                self.edge(0)
                off = self.measure(tmp, "off")
                self.edge(1.0)
                on = self.measure(tmp, "on")
            finally:
                self.hypr("dispatch", f'hl.dsp.window.tag({{tag = "-hyprglass_disabled", window = "address:{victim}"}})')
                self.edge(1.0)
            name, e_on, _ = on[victim]
            _, e_off, _ = off[victim]
            self.assertLess(max((delta(a, b) for a, b in zip(e_on, e_off)), default=0.0), 4.0, f"{name} still lit while excluded: the check would miss it")


if __name__ == "__main__":
    unittest.main(verbosity=2)
