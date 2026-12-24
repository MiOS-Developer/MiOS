#!/usr/bin/env python3
# AI-hint: Black-box cross-platform SSOT & desktop-matched Glass parity acceptance suite across Web/PWA, Linux Portal, and Android Portal (io.mios.portal).
# AI-related: usr/share/mios/mios.toml, usr/share/mios/hyprland/patches/hyprglass-mios-glass.patch, usr/share/mios/branding/mios-app-shell.css, usr/lib/mios/ts/portal/styles.ts, usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py, src/mios-portal/install/mios-autoconfig.cfg, src/mios-portal/src/browser/themes/custom/shared/shared.inc.css, tools/mios-portal-app/app/src/main/java/io/mios/portal/MiOSHyprGlassShader.java
"""Cross-platform MiOS Portal SSOT & desktop-matched Glass parity acceptance tests."""

from __future__ import annotations

import json
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
import xml.etree.ElementTree as ET

ROOT = Path(os.environ.get("MIOS_TEST_ROOT") or Path(__file__).resolve().parents[1])
SSOT_PATH = ROOT / "usr/share/mios/mios.toml"
PATCH_PATH = ROOT / "usr/share/mios/hyprland/patches/hyprglass-mios-glass.patch"

sys.path.insert(0, str(ROOT / "usr/lib/mios"))
sys.path.insert(0, str(ROOT / "usr/lib/mios/agent-pipe"))


def _read(rel: str) -> str:
    return (ROOT / rel).read_text(encoding="utf-8")


def _patch_section(patch_text: str, target_path: str) -> str:
    """Return context + added lines for one file in a unified diff."""
    out: list[str] = []
    active = False
    for line in patch_text.splitlines():
        if line.startswith("diff --git "):
            active = line.endswith(" b/" + target_path)
        elif active and (line.startswith("+") or line.startswith(" ")) and not line.startswith("+++"):
            out.append(line[1:])
    return "\n".join(out)


def _compute_glass_frost(blur_strength: float, blur_iterations: float) -> float:
    return round(4.0 * max(blur_strength, 0.0) * (min(max(blur_iterations, 1.0), 5.0) ** 0.5), 4)


def _node_flags() -> list[str]:
    if not shutil.which("node"):
        raise unittest.SkipTest("node is not installed")
    probe = subprocess.run(["node", "--experimental-strip-types", "-e", "0"], capture_output=True)
    return ["--experimental-strip-types"] if probe.returncode == 0 else []


def _load_vendor_isolated() -> dict:
    with SSOT_PATH.open("rb") as fh:
        return tomllib.load(fh)


def _xml_map(rel: str) -> dict[str, dict[str, str]]:
    root = ET.fromstring(_read(rel))
    out: dict[str, dict[str, str]] = {"color": {}, "dimen": {}, "integer": {}, "bool": {}, "string": {}, "item": {}}
    for el in root:
        name = el.attrib.get("name")
        if not name:
            continue
        if el.tag == "item":
            out["item"][name] = (el.text or "").strip()
            t = el.attrib.get("type")
            if t in out:
                out[t][name] = (el.text or "").strip()
        elif el.tag in out:
            out[el.tag][name] = (el.text or "").strip()
    return out


class TestSsotAndDesktopPatchBaseline(unittest.TestCase):
    """Ground-truth SSOT (mios.toml) + desktop shader (hyprglass-mios-glass.patch) invariants."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.ssot = _load_vendor_isolated()
        cls.patch = PATCH_PATH.read_text(encoding="utf-8")

    def test_mios_toml_and_hyprglass_patch_baseline(self) -> None:
        dec = self.ssot["desktop"]["hyprland"]["config"]["decoration"]
        shell = self.ssot["theme"]["shell"]
        hg = self.ssot["desktop"]["hyprland"]["hyprglass"]
        cfg = hg["config"]
        preset = hg["presets"]["mios"]

        self.assertEqual(dec["rounding"], 28)
        self.assertEqual(float(dec["inactive_opacity"]), 0.93)
        self.assertEqual(float(dec["dim_strength"]), 0.05)
        self.assertEqual(float(shell["corner_power"]), 2.0)
        self.assertEqual(shell["inset_px"], 6)
        self.assertEqual(shell["edge_margin_px"], 8)
        self.assertEqual(shell["dock_height_px"], 56)
        self.assertEqual(shell["app_icon_px"], 32)
        self.assertEqual(shell["drawer_pane_margin_px"], 48)
        self.assertEqual(shell["drawer_fill_opacity_pct"], 75)   # Kabu Dec 22: 55 let windows read through the drawer
        self.assertEqual(shell["fill_opacity_pct"], 22)
        self.assertEqual(shell["outline_opacity_pct"], 14)
        self.assertEqual(shell["scrim_opacity_pct"], 60)
        self.assertEqual(shell["glass_states"]["focused_pct"], 22)
        self.assertEqual(float(cfg["edge_pass"]), 1.0)
        self.assertEqual(float(cfg["edge_pass_width"]), 8.0)

        pstyle = self.ssot["theme"]["portal_style"]
        for key, want in (
            ("radius_px", 20),
            ("touch_px", 44),
            ("field_px", 40),
            ("control_px", 38),
            ("row_px", 36),
            ("compact_px", 30),
            ("hero_px", 48),
            ("gap_px", 16),
            ("focus_px", 2),
            ("shadow_y_px", 14),
            ("shadow_blur_px", 36),
        ):
            self.assertEqual(pstyle[key], want, f"[theme.portal_style].{key} baseline mismatch")

        glow = self.ssot["nanokvm"]["ai_mode"]["agent_glow"]
        self.assertIs(glow["enabled"], True)
        self.assertEqual(glow["bloom_px"], 0)
        self.assertEqual(glow["paused_alpha_pct"], 45)
        self.assertEqual(glow["palette"], ["cursor", "ansi_12_bright_blue", "accent"])

        expected_frost = _compute_glass_frost(float(preset["blur_strength"]), float(preset["blur_iterations"]))
        self.assertEqual(expected_frost, 1.4142)

        shader = _patch_section(self.patch, "src/Shaders.hpp")
        renderer = _patch_section(self.patch, "src/GlassRenderer.cpp")
        self.assertIn("edgePass == 1", shader)
        self.assertIn("edgeThickness * minDim", shader)
        self.assertIn("mios->bezelPx", renderer)
        for const in ("0.15", "0.08", "0.06"):
            self.assertIn(const, shader, f"desktop Shaders.hpp baseline missing constant {const}")


class TestWebPwaGlassParity(unittest.TestCase):
    """Web/PWA SSOT glass parity: mios-app-shell.css, portal_glass.py, styles.ts, and design gate."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.ssot = _load_vendor_isolated()
        preset = cls.ssot["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]
        cls.expected_frost = _compute_glass_frost(float(preset["blur_strength"]), float(preset["blur_iterations"]))
        cls.expected_radius = int(cls.ssot["desktop"]["hyprland"]["config"]["decoration"]["rounding"])
        cls.expected_inset = int(cls.ssot["theme"]["shell"]["inset_px"])
        cls.expected_outline = int(cls.ssot["theme"]["shell"]["outline_opacity_pct"])
        cls.expected_fill = int(cls.ssot["theme"]["shell"]["glass_states"]["focused_pct"])

    def test_app_shell_css_resolves_ssot_without_hardcoded_18px_blur(self) -> None:
        for rel in (
            "usr/share/mios/theme/templates/mios-app-shell.css.tmpl",
            "usr/share/mios/branding/mios-app-shell.css",
        ):
            text = _read(rel)
            with self.subTest(file=rel):
                self.assertFalse("blur(18px)" in text, f"{rel} still hardcodes blur(18px)")

        rendered = _read("usr/share/mios/branding/mios-app-shell.css")
        self.assertNotIn("@MIOS:", rendered)
        self.assertRegex(
            rendered,
            rf"--mios-radius:\s*{self.expected_radius}px\s*;",
            "mios-app-shell.css corner radius drifted from SSOT rounding",
        )
        self.assertIn(
            f"{self.expected_outline}%",
            rendered,
            "mios-app-shell.css outline opacity drifted from SSOT outline_opacity_pct",
        )
        m_inset = re.search(r"--mios-inset:\s*(\d+)px\s*;", rendered)
        if m_inset:
            self.assertEqual(int(m_inset.group(1)), self.expected_inset)

        bf_values = re.findall(r"(?:-webkit-)?backdrop-filter\s*:\s*([^;]+);", rendered)
        blur_calls = [expr for expr in bf_values if "blur(" in expr]
        self.assertTrue(blur_calls, f"mios-app-shell.css missing blur() backdrop-filter rule, got {bf_values!r}")
        frost_str = f"{self.expected_frost:g}"
        preset = self.ssot["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]
        want_strength = float(preset["blur_strength"])
        want_iters = float(preset["blur_iterations"])

        def _matches_ssot_frost(expr: str) -> bool:
            if frost_str in expr:
                return True
            m = re.search(
                r"blur\(\s*calc\(\s*4\s*\*\s*([\d.]+)\s*\*\s*sqrt\(\s*([\d.]+)\s*\)",
                expr,
            )
            if not m:
                return False
            strength, iters = float(m.group(1)), float(m.group(2))
            computed = 4.0 * max(strength, 0.0) * math.sqrt(min(max(iters, 1.0), 5.0))
            return (
                abs(strength - want_strength) < 1e-6
                and abs(iters - want_iters) < 1e-6
                and abs(computed - self.expected_frost) < 1e-3
            )

        self.assertTrue(
            all(_matches_ssot_frost(expr) for expr in blur_calls),
            f"mios-app-shell.css backdrop-filter must resolve SSOT glass_frost ({frost_str}), got {blur_calls!r}",
        )

    def test_portal_glass_py_and_styles_ts_ssot_parity(self) -> None:
        old_env = {k: os.environ.get(k) for k in ("MIOS_VENDOR_TOML", "MIOS_HOST_TOML", "MIOS_USER_TOML", "MIOS_TOML_ROOT")}
        try:
            os.environ["MIOS_VENDOR_TOML"] = str(SSOT_PATH)
            os.environ["MIOS_HOST_TOML"] = "/nonexistent.toml"
            os.environ["MIOS_USER_TOML"] = "/nonexistent.toml"
            os.environ["MIOS_TOML_ROOT"] = str(ROOT)

            from mios_pipe.routing import portal_glass, portal_home  # noqa: PLC0415

            glass = portal_home.glass_tokens(self.ssot)
            style = portal_glass.style_tokens(self.ssot, self.ssot)
            py_css = portal_glass.glass_css_of(glass, style)
        finally:
            for k, v in old_env.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v

        self.assertEqual(glass["dark"]["frost"], self.expected_frost)
        self.assertEqual(glass["light"]["frost"], self.expected_frost)
        self.assertEqual(glass["radius"], self.expected_radius)
        self.assertEqual(glass["inset"], self.expected_inset)

        flags = _node_flags()
        styles_ts = ROOT / "usr/lib/mios/ts/portal/styles.ts"
        with tempfile.TemporaryDirectory() as tmp:
            driver = Path(tmp) / "run.ts"
            driver.write_text(
                f"import {{ glassCss }} from {json.dumps(str(styles_ts))};\n"
                "let raw = ''; process.stdin.on('data', c => raw += c);\n"
                "process.stdin.on('end', () => { const d = JSON.parse(raw); process.stdout.write(glassCss(d.glass, d.style)); });\n",
                encoding="utf-8",
            )
            proc = subprocess.run(
                ["node", *flags, "--no-warnings", str(driver)],
                input=json.dumps({"glass": glass, "style": style}),
                capture_output=True,
                text=True,
                timeout=30,
            )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        ts_css = proc.stdout

        self.assertEqual(py_css, ts_css, "portal_glass.glass_css_of and styles.ts glassCss diverged")
        for needle in (
            f"--mh-rad:{self.expected_radius}px;",
            f"--mh-inset:{self.expected_inset}px;",
            "--mh-rad-in:max(0px,calc(var(--mh-rad) - var(--mh-inset)));",
            f"--mh-fill:{self.expected_fill}%;",
            f"--mh-outline:{self.expected_outline}%;",
            f"blur(calc({self.expected_frost:g} * var(--mh-device-px,1px)))",
            "@media (prefers-reduced-transparency:reduce)",
            "@media (forced-colors:active)",
            "@media (prefers-reduced-motion:reduce)",
        ):
            self.assertIn(needle, ts_css, f"Web/PWA glass CSS missing {needle!r}")

        pstyle = self.ssot["theme"]["portal_style"]
        for key, css_var in (
            ("radius_px", "--mh-radius"),
            ("touch_px", "--mh-touch"),
            ("field_px", "--mh-field"),
            ("control_px", "--mh-control"),
            ("row_px", "--mh-row"),
            ("compact_px", "--mh-compact"),
            ("hero_px", "--mh-hero"),
            ("gap_px", "--mh-gap"),
            ("focus_px", "--mh-focus"),
            ("shadow_y_px", "--mh-shadow-y"),
            ("shadow_blur_px", "--mh-shadow-blur"),
        ):
            self.assertIn(f"{css_var}:{pstyle[key]}px;", ts_css, f"Web/PWA CSS missing SSOT portal_style {css_var}")

        self.assertNotRegex(
            ts_css,
            r"blur\(calc\([^)]*\*\s*[46](?:\.0)?\s*\*",
            "Web/PWA frost scaling must not apply arbitrary 4x/6x multiplier",
        )
        home_js = _read("usr/share/mios/portal/home.js")
        self.assertIn("--mh-rad-in:max(0px,calc(var(--mh-rad) - var(--mh-inset)));", home_js)
        self.assertRegex(_read("usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py"), r"_bounded\(rad_in,\s*0,\s*4096,")
        self.assertRegex(_read("usr/lib/mios/ts/portal/styles.ts"), r"bounded\(gRad as number,\s*0,\s*4096,")

    def test_design_language_web_and_reference_clean(self) -> None:
        gate_proc = subprocess.run(
            [
                sys.executable,
                "-m",
                "unittest",
                "tests/test-design-language.py",
                "-k",
                "test_portal_web_glass_tokens_match_ssot",
                "-k",
                "TestDesignReference",
            ],
            cwd=str(ROOT),
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(gate_proc.returncode, 0, gate_proc.stdout + gate_proc.stderr)
        if "spiral_depth" not in json.dumps(self.ssot):
            self.assertNotIn('"spiral_depth"', _read("usr/share/doc/mios/reference/mios-design.html"))


class TestLinuxPortalGlassParity(unittest.TestCase):
    """Linux Portal SSOT parity across chrome CSS, autoconfig, light/dark, and accessibility."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.ssot = _load_vendor_isolated()
        preset = cls.ssot["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]
        cls.expected_frost = _compute_glass_frost(float(preset["blur_strength"]), float(preset["blur_iterations"]))
        cls.expected_radius = int(cls.ssot["desktop"]["hyprland"]["config"]["decoration"]["rounding"])
        cls.expected_inset = int(cls.ssot["theme"]["shell"]["inset_px"])
        cls.expected_outline = int(cls.ssot["theme"]["shell"]["outline_opacity_pct"])
        cls.expected_fill = int(cls.ssot["theme"]["shell"]["glass_states"]["focused_pct"])
        cls.expected_edge_pass = float(cls.ssot["desktop"]["hyprland"]["hyprglass"]["config"]["edge_pass"])

    def test_dual_autoconfig_targets_stay_in_sync_and_resolved(self) -> None:
        src_cfg = _read("src/mios-portal/install/mios-autoconfig.cfg")
        lib_cfg = _read("usr/lib/mios/portal/mios-autoconfig.cfg")
        self.assertEqual(src_cfg, lib_cfg, "dual mios-autoconfig.cfg targets drifted out of sync")
        self.assertNotIn("@MIOS:", src_cfg)

        shared_css = _read("src/mios-portal/src/browser/themes/custom/shared/shared.inc.css")
        self.assertNotIn("@MIOS:", shared_css)
        self.assertIn(f"--mios-chrome-radius: {self.expected_radius}px;", shared_css)
        self.assertIn(f"--mios-chrome-inset: {self.expected_inset}px;", shared_css)
        self.assertIn("--mios-chrome-inner-radius: max(0px, calc(var(--mios-chrome-radius) - var(--mios-chrome-inset)));", shared_css)
        self.assertIn(f"{self.expected_fill}%", shared_css)
        self.assertIn(f"{self.expected_outline}%", shared_css)

    def _eval_autoconfig_panel_sheet(self, cfg_text: str) -> tuple[str, str]:
        flags = _node_flags()
        script = r"""
const fs = require('fs'), vm = require('vm');
const text = fs.readFileSync(0, 'utf8');
const start = text.indexOf('const miosPanelOptions = ');
const end = text.indexOf('function ensureMiOSChatProvider(');
if (start < 0 || end <= start) throw new Error('missing panel sheet section');
const section = text.slice(start, end);
const ctx = { Cu: { importGlobalProperties() {} }, Services: { appinfo: { OS: 'Linux' }, prefs: { getDefaultBranch() { return { getPrefType() { return 0; }, getStringPref() { return ''; } }; }, PREF_INVALID: 0 }, env: { get() { return ''; } } } };
vm.createContext(ctx);
vm.runInContext(section, ctx);
process.stdout.write(JSON.stringify({ edge: ctx.miosEdgeLight(), sheet: ctx.miosPanelSheet() }));
"""
        proc = subprocess.run(
            ["node", *flags, "-e", script],
            input=cfg_text,
            capture_output=True,
            text=True,
            timeout=20,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        data = json.loads(proc.stdout)
        return data["edge"], data["sheet"]

    def test_linux_portal_resolves_frost_edge_pass_light_dark_and_a11y(self) -> None:
        cfg_text = _read("src/mios-portal/install/mios-autoconfig.cfg")
        edge_uri, sheet = self._eval_autoconfig_panel_sheet(cfg_text)

        self.assertNotIn("blur(18px)", sheet)
        m_blur = re.search(r"blur\(calc\(([\d.]+)\s*\*\s*var\(--mios-device-px,\s*1px\)\)\)", sheet)
        self.assertIsNotNone(m_blur, "miosPanelSheet() missing SSOT calc(... * var(--mios-device-px, 1px)) blur")
        self.assertAlmostEqual(float(m_blur.group(1)), self.expected_frost, places=4)

        self.assertIn(f"--mios-radius: calc({self.expected_radius} * var(--mios-px));", sheet)
        self.assertIn(f"--mios-inset: calc({self.expected_inset} * var(--mios-px));", sheet)
        self.assertIn(f"--mios-gap: calc({int(self.ssot['theme']['shell']['edge_margin_px'])} * var(--mios-px));", sheet)
        self.assertIn("--mios-inner-radius:", sheet)
        m_power = re.search(r"--mios-corner-power:\s*([\d.]+)\s*;", sheet)
        self.assertIsNotNone(m_power, "miosPanelSheet() missing --mios-corner-power")
        self.assertAlmostEqual(float(m_power.group(1)), float(self.ssot["theme"]["shell"]["corner_power"]), places=4)
        self.assertIn(f"{self.expected_fill}%", sheet)
        self.assertIn(f"{self.expected_outline}%", sheet)
        self.assertNotRegex(
            sheet,
            r"blur\(calc\([^)]*\*\s*[46](?:\.0)?\s*\*",
            "Linux Portal frost scaling must not apply arbitrary 4x/6x multiplier",
        )

        # Edge light SVG reflects 1 + edge_pass gain
        self.assertIn("data:image/svg+xml,", edge_uri)
        preset = self.ssot["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]
        expected_lit_opacity = (1.0 + self.expected_edge_pass) * float(preset["bevel_strength"])
        self.assertIn(f"stop-opacity%3D%22{expected_lit_opacity:g}%22", edge_uri)

        # Light/dark theme support (cannot hardcode dark-only without a light-mode rule)
        shared_tmpl = _read("usr/share/mios/theme/templates/portal-shared.inc.css.tmpl")
        shared_css = _read("src/mios-portal/src/browser/themes/custom/shared/shared.inc.css")
        auto_tmpl = _read("usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl")

        light_pattern = re.compile(r"prefers-color-scheme:\s*light|data-theme\s*=\s*[\"']?light|color-scheme:\s*light|lwt-theme|:-moz-lwtheme-darktext")
        for label, content in (
            ("portal-shared.inc.css.tmpl", shared_tmpl),
            ("shared.inc.css", shared_css),
            ("miosPanelSheet()", sheet),
        ):
            self.assertRegex(
                content,
                light_pattern,
                f"{label} lacks light/dark theme parity rules",
            )

        # Accessibility rules: reduced transparency, forced colors, reduced motion
        combined_chrome = shared_css + "\n" + sheet
        combined_tmpl = shared_tmpl + "\n" + auto_tmpl
        for a11y in ("prefers-reduced-transparency", "forced-colors", "prefers-reduced-motion"):
            self.assertIn(a11y, combined_chrome, f"Linux Portal rendered chrome/panels missing {a11y} accessibility rule")
            self.assertIn(a11y, combined_tmpl, f"Linux Portal templates missing {a11y} accessibility rule")
        self.assertRegex(
            combined_chrome,
            re.compile(r"prefers-reduced-transparency[\s\S]*backdrop-filter\s*:\s*none", re.MULTILINE),
            "Linux Portal prefers-reduced-transparency must disable backdrop-filter",
        )


class TestAndroidPortalGlassParity(unittest.TestCase):
    """Android Portal (io.mios.portal) SSOT XML, zero-runtime-dep, and two-pass shader parity."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.ssot = _load_vendor_isolated()
        preset = cls.ssot["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]
        cls.expected_frost = _compute_glass_frost(float(preset["blur_strength"]), float(preset["blur_iterations"]))
        cls.expected_radius = int(cls.ssot["desktop"]["hyprland"]["config"]["decoration"]["rounding"])
        cls.expected_inset = int(cls.ssot["theme"]["shell"]["inset_px"])
        cls.expected_margin = int(cls.ssot["theme"]["shell"]["edge_margin_px"])
        cls.expected_outline = int(cls.ssot["theme"]["shell"]["outline_opacity_pct"])
        cls.expected_fill = int(cls.ssot["theme"]["shell"]["glass_states"]["focused_pct"])
        cls.expected_edge_pass = float(cls.ssot["desktop"]["hyprland"]["hyprglass"]["config"]["edge_pass"])
        cls.expected_edge_width = float(cls.ssot["desktop"]["hyprland"]["hyprglass"]["config"]["edge_pass_width"])

    def test_zero_third_party_runtime_dependencies(self) -> None:
        gradle = _read("tools/mios-portal-app/app/build.gradle")
        m = re.search(r"dependencies\s*\{([\s\S]*?)\}", gradle)
        self.assertIsNotNone(m, "build.gradle missing dependencies block")
        runtime_deps: list[str] = []
        for raw in m.group(1).splitlines():
            line = raw.split("//", 1)[0].strip()
            if not line:
                continue
            if re.match(r"^(?:implementation|api|compileOnly|runtimeOnly)\b", line):
                runtime_deps.append(line)
        self.assertEqual(runtime_deps, [], f"Android app must have 0 third-party runtime dependencies, found: {runtime_deps}")

    def test_generated_xml_and_theme_tokens_match_ssot(self) -> None:
        light_glass = _xml_map("tools/mios-portal-app/app/src/main/res/values/mios_glass_generated.xml")
        dark_glass = _xml_map("tools/mios-portal-app/app/src/main/res/values-night/mios_glass_generated.xml")
        light_theme = _xml_map("tools/mios-portal-app/app/src/main/res/values/mios_theme_generated.xml")
        dark_theme = _xml_map("tools/mios-portal-app/app/src/main/res/values-night/mios_theme_generated.xml")
        brand = _xml_map("tools/mios-portal-app/app/src/main/res/values/mios_brand_generated.xml")

        gecko = self.ssot["desktop"]["portal"]["gecko"]
        shell = self.ssot["theme"]["shell"]
        pstyle = self.ssot["theme"]["portal_style"]
        dec = self.ssot["desktop"]["hyprland"]["config"]["decoration"]
        blur_cfg = dec["blur"]
        glow = self.ssot["nanokvm"]["ai_mode"]["agent_glow"]

        self.assertEqual(brand["string"]["app_name"], gecko["name"])
        self.assertEqual(brand["string"]["app_short_name"], gecko["short_name"])

        # Inner radius parity: rounding - inset_px == 22dp (matching --mh-rad-in / --mios-chrome-inner-radius)
        self.assertEqual(light_glass["dimen"]["mios_corner_radius"], f"{self.expected_radius}dp")
        self.assertEqual(light_glass["dimen"]["mios_corner_radius_sm"], f"{max(0, self.expected_radius - self.expected_inset)}dp")

        # [theme.shell] + [theme.portal_style] + [desktop.hyprland.config.decoration] + [nanokvm.ai_mode.agent_glow] XML projections
        for key, want in (
            ("mios_portal_radius", f"{pstyle['radius_px']}dp"),
            ("mios_inset", f"{self.expected_inset}dp"),
            ("mios_edge_margin", f"{self.expected_margin}dp"),
            ("mios_focus_width", f"{pstyle['focus_px']}dp"),
            ("mios_touch_target", f"{pstyle['touch_px']}dp"),
            ("mios_field_height", f"{pstyle['field_px']}dp"),
            ("mios_control_height", f"{pstyle['control_px']}dp"),
            ("mios_row_height", f"{pstyle['row_px']}dp"),
            ("mios_compact_height", f"{pstyle['compact_px']}dp"),
            ("mios_hero_size", f"{pstyle['hero_px']}dp"),
            ("mios_shadow_y", f"{pstyle['shadow_y_px']}dp"),
            ("mios_shadow_blur", f"{pstyle['shadow_blur_px']}dp"),
            ("mios_gap", f"{pstyle['gap_px']}dp"),
            ("mios_dock_height", f"{shell['dock_height_px']}dp"),
            ("mios_app_icon_size", f"{shell['app_icon_px']}dp"),
            ("mios_drawer_pane_margin", f"{shell['drawer_pane_margin_px']}dp"),
            ("mios_agent_glow_bloom", f"{glow['bloom_px']}dp"),
            ("mios_edge_pass_width", f"{self.expected_edge_width:g}dp"),
        ):
            self.assertEqual(light_glass["dimen"][key], want, f"XML dimen {key} drifted from SSOT")

        for key, want in (
            ("mios_drawer_fill_pct", int(shell["drawer_fill_opacity_pct"])),
            ("mios_shell_scrim_pct", int(shell["scrim_opacity_pct"])),
            ("mios_agent_glow_paused_alpha_pct", int(glow["paused_alpha_pct"])),
        ):
            self.assertEqual(int(light_glass["integer"][key]), want, f"XML integer {key} drifted from SSOT")

        self.assertEqual(light_glass["bool"]["mios_agent_glow_enabled"], "true" if glow["enabled"] else "false")

        for key, want in (
            ("mios_corner_power", float(shell["corner_power"])),
            ("mios_edge_pass", self.expected_edge_pass),
            ("mios_refraction_flow", float(self.ssot["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]["refraction_flow"])),
            ("mios_blur_noise", float(blur_cfg["noise"])),
            ("mios_blur_vibrancy", float(blur_cfg["vibrancy"])),
            ("mios_blur_vibrancy_darkness", float(blur_cfg["vibrancy_darkness"])),
            ("mios_blur_contrast", float(blur_cfg["contrast"])),
            ("mios_blur_brightness", float(blur_cfg["brightness"])),
            ("mios_inactive_opacity", float(dec["inactive_opacity"])),
            ("mios_dim_strength", float(dec["dim_strength"])),
        ):
            self.assertAlmostEqual(float(light_glass["dimen"][key]), want, places=4, msg=f"XML float {key} drifted from SSOT")

        dark_preset = self.ssot["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]["dark"]
        self.assertEqual(float(dark_glass["dimen"]["mios_adaptive_dim"]), float(dark_preset["adaptive_dim"]))
        self.assertEqual(float(dark_glass["dimen"]["mios_tint_alpha"]), float(dark_preset["tint_alpha"]))
        self.assertIn("mios_adaptive_dim", light_glass["dimen"])

        for label, gxml, txml, is_dark in (
            ("light", light_glass, light_theme, "false"),
            ("dark", dark_glass, dark_theme, "true"),
        ):
            with self.subTest(mode=label):
                self.assertEqual(gxml["bool"]["mios_is_dark_theme"], is_dark)
                self.assertAlmostEqual(float(gxml["dimen"]["mios_glass_frost_sigma"]), self.expected_frost, places=4)
                self.assertEqual(int(gxml["integer"]["mios_glass_fill_pct"]), self.expected_fill)
                self.assertEqual(int(gxml["integer"]["mios_glass_outline_pct"]), self.expected_outline)
                self.assertIn("mios_page_bg", txml["color"])
                self.assertIn("mios_glass_fill", txml["color"])
                for idx in range(3):
                    self.assertIn(f"mios_agent_glow_{idx}", txml["color"])

        tokens_java = _read("tools/mios-portal-app/app/src/main/java/io/mios/portal/MiOSThemeTokens.java")
        for field in (
            "edgePass",
            "edgePassWidthPx",
            "refractionFlow",
            "adaptiveDim",
            "frostSigmaPx",
            "brightness",
            "contrast",
            "blurNoise",
            "blurVibrancy",
            "blurVibrancyDarkness",
            "blurBrightness",
            "blurContrast",
            "dockHeightPx",
            "appIconSizePx",
            "agentGlow0",
            "agentGlow1",
            "agentGlow2",
            "agentGlowEnabled",
            "agentGlowBloomPx",
            "agentGlowPausedAlphaPct",
        ):
            self.assertIn(field, tokens_java)

    def test_shader_two_pass_desktop_contract(self) -> None:
        shader_java = _read("tools/mios-portal-app/app/src/main/java/io/mios/portal/MiOSHyprGlassShader.java")
        tokens_java = _read("tools/mios-portal-app/app/src/main/java/io/mios/portal/MiOSThemeTokens.java")
        backdrop_java = _read("tools/mios-portal-app/app/src/main/java/io/mios/portal/MiOSBackdropView.java")

        # Required SSOT uniforms & bindings
        for uniform, field in (
            ("uEdgePassWidth", "edgePassWidthPx"),
            ("uRefractionFlow", "refractionFlow"),
            ("uAdaptiveDim", "adaptiveDim"),
            ("uNoise", "blurNoise"),
            ("uContrast", "blurContrast"),
            ("uBrightness", "blurBrightness"),
            ("uVibrancy", "blurVibrancy"),
            ("uVibrancyDarkness", "blurVibrancyDarkness"),
            ("uTintAlpha", "tintAlpha"),
        ):
            self.assertTrue(f"uniform float {uniform}" in shader_java, f"MiOSHyprGlassShader.java missing uniform float {uniform}")
            self.assertRegex(
                shader_java,
                rf'setFloatUniform\(\s*"{uniform}"',
                f"MiOSHyprGlassShader.java does not bind {uniform}",
            )
            self.assertTrue(field in tokens_java, f"MiOSThemeTokens.java missing {field}")

        # Forbidden drifted literal clamps & arbitrary 4x/6x frost multipliers
        self.assertFalse("0.96f" in shader_java, "MiOSHyprGlassShader.java still hardcodes 0.96f brightness multiplier")
        self.assertNotRegex(
            shader_java,
            r"Math\.max\(\s*6f\s*,[^)]*2\.2f",
            "MiOSHyprGlassShader.java still has hardcoded max(6f, ... 2.2f) frost clamp",
        )
        self.assertNotRegex(
            shader_java,
            r"frostSigmaPx\s*\*\s*(?:safeDensity|density)\s*\*\s*[46](?:\.0)?f",
            "MiOSHyprGlassShader.java frostRadius must not multiply frostSigmaPx by 4x/6x",
        )
        self.assertNotRegex(
            backdrop_java,
            r"frostSigmaPx\s*\*\s*(?:tokens\.)?density\s*\*\s*[46](?:\.0)?f",
            "MiOSBackdropView.java must not apply arbitrary 4x/6x multiplier to frostSigmaPx",
        )
        for drifted in ("* 0.32", "* 0.22", "* 0.09"):
            self.assertFalse(drifted in shader_java, f"MiOSHyprGlassShader.java still uses drifted constant {drifted!r}")

        # Desktop Shaders.hpp bevel scaling & two-pass edge constants (base pane 1.0x + edge-pass uEdgeGain with uEdgePassWidth)
        self.assertRegex(
            shader_java,
            r"min\(\s*uBevelSize\s*,\s*\(\s*uBevelSize\s*/\s*(?:28\.0|max\(\s*28\.0\s*\*\s*uDensity[^)]*\))\s*\)\s*\*\s*minDim\s*\)",
            "MiOSHyprGlassShader.java must implement desktop min(uBevelSize, (uBevelSize / 28.0[*uDensity]) * minDim) bevel scaling",
        )
        for desktop_const in ("0.15", "0.08", "0.06"):
            self.assertTrue(
                desktop_const in shader_java,
                f"MiOSHyprGlassShader.java missing desktop Shaders.hpp constant {desktop_const}",
            )

        # Edge pass proximity must be computed separately from wide pane edgeThickness * minDim
        self.assertRegex(
            shader_java,
            r"uEdgePassWidth",
            "MiOSHyprGlassShader.java must compute edge-pass falloff from uEdgePassWidth separately from wide pane edgeThickness",
        )
        self.assertRegex(
            shader_java,
            r"uEdgeGain",
            "MiOSHyprGlassShader.java must apply uEdgeGain to the narrow edge-pass light",
        )


if __name__ == "__main__":
    unittest.main()
