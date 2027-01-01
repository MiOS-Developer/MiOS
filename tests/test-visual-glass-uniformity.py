#!/usr/bin/env python3
# AI-hint: Cross-surface visual shape, size, radius, and Glass-preservation contract test across Hyprland,
# Quickshell, Greeter, Displays, and Rofi against usr/share/mios/mios.toml SSOT tokens (positive + negative controls).
# AI-related: usr/share/mios/mios.toml, usr/libexec/mios/ux/wm_config_gen.py, usr/share/mios/hyprland/hyprland.conf,
# usr/share/mios/quickshell/GlassSurface.qml, usr/share/mios/quickshell/NotificationCenter.qml,
# usr/share/mios/greeter/shell.qml, usr/share/mios/greeter/GlassButton.qml, usr/share/mios/greeter/GlassField.qml,
# usr/share/mios/displays/Displays.qml, usr/share/mios/rofi/config.rasi
# AI-functions: load_ssot, check_hyprland_rounding, check_glass_preservation, check_greeter_uniformity, check_displays_uniformity, check_notification_concentric, check_rofi_concentric
"""Verify unified SSOT shape/size/radius geometry and newest Glass preservation across all desktop surfaces."""
import pathlib
import re
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]


def load_ssot(root: pathlib.Path = ROOT) -> dict:
    with open(root / "usr/share/mios/mios.toml", "rb") as f:
        return tomllib.load(f)


def check_hyprland_rounding(conf_text: str, ssot: dict) -> list[str]:
    want = ssot["desktop"]["hyprland"]["config"]["decoration"]["rounding"]
    m = re.search(r"^\s*rounding\s*=\s*(\d+)\s*$", conf_text, re.M)
    if not m:
        return ["hyprland.conf missing decoration rounding"]
    got = int(m.group(1))
    if got != want:
        return [f"hyprland.conf rounding={got} diverges from SSOT [desktop.hyprland.config.decoration].rounding={want}"]
    return []


def check_glass_preservation(glass_surface_text: str, ssot: dict) -> list[str]:
    errs = []
    hg = ssot["desktop"]["hyprland"]["hyprglass"]
    if not hg.get("enabled") or hg["config"].get("default_preset") != "mios":
        errs.append("SSOT hyprglass mios default preset disabled or missing")
    preset = hg.get("presets", {}).get("mios", {})
    for key in ("blur_strength", "refraction_strength", "fresnel_strength", "specular_strength", "bevel_strength"):
        if not isinstance(preset.get(key), (int, float)) or preset[key] <= 0:
            errs.append(f"SSOT hyprglass mios preset missing positive {key}")
    for token in ("property bool specular:", "id: innerSpecular", "specularColor", "rimColor"):
        if token not in glass_surface_text:
            errs.append(f"GlassSurface.qml missing newest Glass specular token: {token}")
    return errs


def check_notification_concentric(nc_text: str) -> list[str]:
    errs = []
    if re.search(r"^\s*radius\s*:\s*Glass\.radius\s*$", nc_text, re.M):
        errs.append("NotificationCenter.qml inner card uses raw Glass.radius instead of concentric Glass.inner(...)")
    if "Glass.inner(Glass.radius, Glass.panelPad)" not in nc_text:
        errs.append("NotificationCenter.qml inner card missing concentric Glass.inner(Glass.radius, Glass.panelPad)")
    if "specular: true" not in nc_text:
        errs.append("NotificationCenter.qml inner card missing specular: true")
    return errs


def check_greeter_uniformity(shell_text: str, button_text: str, field_text: str) -> list[str]:
    errs = []
    if re.search(r"^\s*radius\s*:\s*height\s*/\s*2\s*$", button_text, re.M):
        errs.append("greeter/GlassButton.qml uses unclamped radius: height / 2")
    # The button inherits its radius; require the actual shared surface and
    # the greeter's theme clamp, not a second radius implementation on the button.
    greeter = ROOT / "usr/share/mios/greeter"
    shared = ROOT / "usr/share/mios/quickshell/GlassSurface.qml"
    if not (
        re.search(r"^GlassSurface\s*\{", button_text, re.M)
        and not re.search(r"^\s*radius\s*:", button_text, re.M)
        and (greeter / "GlassSurface.qml").resolve() == shared.resolve()
        and "property real radius: Glass.corner(Math.min(width, height))" in shared.read_text()
        and "Math.min(design.radius_px, Math.max(0, h) / 2)" in (greeter / "Glass.qml").read_text()
    ):
        errs.append("greeter/GlassButton.qml missing SSOT-clamped radius")
    if re.search(r"^\s*radius\s*:\s*Math\.min\(theme\.radius,\s*28\)\s*$", shell_text, re.M):
        errs.append("greeter/shell.qml hardcodes 28 in card radius")
    if re.search(r"^\s*radius\s*:\s*parent\.radius\s*$", shell_text, re.M):
        errs.append("greeter/shell.qml inner highlight uses non-concentric parent.radius")
    for name, txt in (("shell.qml", shell_text), ("GlassButton.qml", button_text), ("GlassField.qml", field_text)):
        if re.search(r"^\s*border\.width\s*:\s*1\s*$", txt, re.M):
            errs.append(f"greeter/{name} hardcodes border.width: 1")
    return errs


def check_displays_uniformity(disp_text: str) -> list[str]:
    errs = []
    if re.search(r"^\s*border\.width\s*:\s*1\s*$", disp_text, re.M):
        errs.append("displays/Displays.qml hardcodes border.width: 1")
    if re.search(r"^\s*radius\s*:\s*(height\s*/\s*2|theme\.edgeMargin\b)", disp_text, re.M):
        errs.append("displays/Displays.qml uses non-uniform unclamped or edgeMargin radius")
    if "function cornerFor(" not in disp_text or "function innerRadius(" not in disp_text:
        errs.append("displays/Displays.qml missing shared cornerFor/innerRadius helpers")
    return errs


def check_rofi_concentric(rofi_text: str, ssot: dict) -> list[str]:
    errs = []
    r = ssot["desktop"]["hyprland"]["config"]["decoration"]["rounding"]
    bar = ssot["theme"]["shell"]["top_height_px"]
    pad = max(ssot["theme"]["shell"]["inset_px"], r - bar // 2)
    inner = max(0, r - pad)
    if f"border-radius: {r}px;" not in rofi_text:
        errs.append(f"rofi/config.rasi missing window border-radius: {r}px")
    if f"padding: {pad}px;" not in rofi_text:
        errs.append(f"rofi/config.rasi missing concentric window padding: {pad}px")
    if f"border-radius: {inner}px;" not in rofi_text:
        errs.append(f"rofi/config.rasi missing concentric element border-radius: {inner}px")
    return errs


class TestVisualGlassUniformity(unittest.TestCase):
    def setUp(self):
        self.ssot = load_ssot()

    def test_positive_all_surfaces_uniform_and_glass_preserved(self):
        self.assertEqual(check_hyprland_rounding((ROOT / "usr/share/mios/hyprland/hyprland.conf").read_text(), self.ssot), [])
        self.assertEqual(check_glass_preservation((ROOT / "usr/share/mios/quickshell/GlassSurface.qml").read_text(), self.ssot), [])
        self.assertEqual(check_notification_concentric((ROOT / "usr/share/mios/quickshell/NotificationCenter.qml").read_text()), [])
        self.assertEqual(
            check_greeter_uniformity(
                (ROOT / "usr/share/mios/greeter/shell.qml").read_text(),
                (ROOT / "usr/share/mios/greeter/GlassButton.qml").read_text(),
                (ROOT / "usr/share/mios/greeter/GlassField.qml").read_text(),
            ),
            [],
        )
        self.assertEqual(check_displays_uniformity((ROOT / "usr/share/mios/displays/Displays.qml").read_text()), [])
        self.assertEqual(check_rofi_concentric((ROOT / "usr/share/mios/rofi/config.rasi").read_text(), self.ssot), [])

    def test_displays_app_imports_only_from_its_own_folder(self):
        # Quickshell refuses a script outside the folder it starts from, and the whole app then fails to open.
        folder = ROOT / "usr/share/mios/displays"
        imports = re.findall(r'^import "([^"]+)"', (folder / "Displays.qml").read_text(encoding="utf-8"), re.M)
        self.assertIn("Brightness.js", imports)
        for name in imports:
            self.assertNotIn("..", name)
            self.assertTrue((folder / name).exists(), name)

    def test_negative_controls_catch_regressions(self):
        self.assertTrue(check_hyprland_rounding("decoration {\n    rounding = 12\n}", self.ssot))
        self.assertTrue(check_glass_preservation("Item { }", self.ssot))
        self.assertTrue(check_notification_concentric("GlassSurface {\n    radius: Glass.radius\n    specular: true\n}"))
        self.assertTrue(check_greeter_uniformity("", "GlassSurface {\n radius: 28\n}", ""))
        self.assertTrue(check_greeter_uniformity("radius: Math.min(theme.radius, 28)\nborder.width: 1", "radius: height / 2", "border.width: 1"))
        self.assertTrue(check_displays_uniformity("Rectangle {\n    radius: theme.edgeMargin\n    border.width: 1\n}"))
        self.assertTrue(check_rofi_concentric("window { border-radius: 28px; padding: 8px; }", self.ssot))


if __name__ == "__main__":
    unittest.main()
