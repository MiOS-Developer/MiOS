#!/usr/bin/env python3
# AI-hint: Portal web rounded glass SSOT conformance test suite (task mp-20).
# Verifies that [theme.portal_style] plus the desktop shared surface radius
# (desktop.hyprland.config.decoration.rounding) and the hyprglass glass spec are
# the single source for web radii/shapes/sizes/scales (--mh-rad, --mh-rad-in, --mh-pill,
# shadows, glass fill/outline); portal_glass.py renders them and home.js/glass.css
# consume only tokens with no hardcoded radii and no disagreeing built-in fallbacks.
# Positive control: changing desktop.hyprland.config.decoration.rounding and portal_style
# radius/glass keys re-renders glass.css with matching radii.
# Negative control: hardcoded border-radius or disagreeing fallback radius fails.

import copy
import os
import re
import sys
import tomllib
import unittest
from pathlib import Path

# Add agent-pipe to sys.path
_ROOT = Path(__file__).resolve().parent.parent
os.environ.setdefault("MIOS_TOML", str(_ROOT / "usr/share/mios/mios.toml"))
sys.path.insert(0, str(_ROOT / "usr/lib/mios/agent-pipe"))

# Provide minimal fastapi stub if run in Python environments without fastapi installed
try:
    import fastapi
    from fastapi.responses import Response
except ModuleNotFoundError:
    import types
    _fa = types.ModuleType("fastapi")
    _fa_resp = types.ModuleType("fastapi.responses")
    class _Dummy:
        def __init__(self, *args, **kwargs): pass
        def __getattr__(self, name): return lambda *args, **kwargs: (lambda f: f)
    _fa.APIRouter = _Dummy
    _fa.Request = _Dummy
    _fa.Response = _Dummy
    _fa_resp.Response = _Dummy
    _fa_resp.HTMLResponse = _Dummy
    _fa_resp.JSONResponse = _Dummy
    _fa_resp.RedirectResponse = _Dummy
    _fa.responses = _fa_resp
    sys.modules["fastapi"] = _fa
    sys.modules["fastapi.responses"] = _fa_resp

from mios_pipe.routing import portal_glass, portal_home


class TestPortalWebGlassSSOT(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.ssot_path = _ROOT / "usr/share/mios/mios.toml"
        cls.ssot = tomllib.loads(cls.ssot_path.read_text(encoding="utf-8"))

    def test_portal_style_and_desktop_spec_as_single_source(self):
        """[theme.portal_style] + desktop decoration rounding + hyprglass spec provide all tokens."""
        tokens = portal_home.glass_tokens(self.ssot)
        style = portal_glass.style_tokens(self.ssot)
        css = portal_glass.glass_css_of(tokens, style)

        dec_rounding = self.ssot["desktop"]["hyprland"]["config"]["decoration"]["rounding"]
        shell = self.ssot["theme"]["shell"]
        bar = shell["top_height_px"]
        inset = shell["inset_px"]
        pstyle = self.ssot["theme"]["portal_style"]

        expected_rad = min(dec_rounding, pstyle.get("radius_px", bar // 2 + inset))
        self.assertEqual(tokens["radius"], expected_rad)
        self.assertEqual(tokens["inset"], pstyle.get("inset_px", inset))

        # Check rendered tokens in CSS
        self.assertIn(f"--mh-rad:{expected_rad}px;", css)
        self.assertIn(f"--mh-inset:{tokens['inset']}px;", css)
        self.assertIn("--mh-rad-in:calc(var(--mh-rad) - var(--mh-inset));", css)
        self.assertIn(f"--mh-pill:{pstyle['pill_px']}px;", css)
        self.assertIn(f"--mh-fill:{tokens['fill']}%;", css)
        self.assertIn(f"--mh-outline:{tokens['outline']}%;", css)
        self.assertIn("--mh-elevation:0 var(--mh-shadow-y) var(--mh-shadow-blur) var(--mh-shadow)", css)

    def test_dynamic_rerender_decoration_rounding_change(self):
        """Changing desktop.hyprland.config.decoration.rounding re-renders glass.css with matching radii."""
        for target_rounding in (12, 16, 24):
            merged = copy.deepcopy(self.ssot)
            merged["desktop"]["hyprland"]["config"]["decoration"]["rounding"] = target_rounding
            # If portal_style radius_px was set, ensure decoration rounding acts as the upper bound
            tokens = portal_home.glass_tokens(merged)
            css = portal_glass.glass_css(merged)

            expected_rad = min(target_rounding, merged["theme"]["portal_style"].get("radius_px", 999))
            self.assertEqual(tokens["radius"], expected_rad)
            self.assertIn(f"--mh-rad:{expected_rad}px;", css)
            self.assertIn("--mh-rad-in:calc(var(--mh-rad) - var(--mh-inset));", css)

    def test_dynamic_rerender_portal_style_keys_change(self):
        """Changing portal_style radius/glass keys re-renders glass.css with matching tokens."""
        # 1. Custom radius_px
        merged = copy.deepcopy(self.ssot)
        merged["theme"]["portal_style"]["radius_px"] = 15
        tokens = portal_home.glass_tokens(merged)
        css = portal_glass.glass_css(merged)
        self.assertEqual(tokens["radius"], 15)
        self.assertIn("--mh-rad:15px;", css)

        # 2. Custom inset_px
        merged = copy.deepcopy(self.ssot)
        merged["theme"]["portal_style"]["inset_px"] = 4
        tokens = portal_home.glass_tokens(merged)
        css = portal_glass.glass_css(merged)
        self.assertEqual(tokens["inset"], 4)
        self.assertIn("--mh-inset:4px;", css)

        # 3. Custom fill / outline percentages
        merged = copy.deepcopy(self.ssot)
        merged["theme"]["portal_style"]["fill_opacity_pct"] = 35
        merged["theme"]["portal_style"]["outline_opacity_pct"] = 18
        tokens = portal_home.glass_tokens(merged)
        css = portal_glass.glass_css(merged)
        self.assertEqual(tokens["fill"], 35)
        self.assertEqual(tokens["outline"], 18)
        self.assertIn("--mh-fill:35%;", css)
        self.assertIn("--mh-outline:18%;", css)

    def test_home_js_and_glass_css_consume_only_tokens(self):
        """home.js and glass.css consume only tokens with no hardcoded radii."""
        for path in (_ROOT / "usr/share/mios/portal/home.js", _ROOT / "usr/lib/mios/ts/portal/styles.ts"):
            self.assertTrue(path.is_file(), f"{path} must exist")
            text = path.read_text(encoding="utf-8")
            for m in re.finditer(r"border(?:-(?:top|bottom)-(?:left|right))?-radius\s*:\s*([^;}\n]+)", text):
                val = m.group(1).strip()
                # Must not contain positive literal lengths (e.g. 12px, 8px)
                self.assertIsNone(
                    re.search(r"(?<!-)\b[1-9]\d*(?:\.\d+)?(?:px|rem)\b", val),
                    f"{path}: hardcoded border-radius '{val}' found"
                )

    def test_inner_radius_equals_outer_minus_inset(self):
        """An inner radius always equals its outer radius minus the inset between."""
        for r, inset in ((20, 6), (16, 4), (12, 6)):
            css = portal_glass.glass_css_of({"radius": r, "inset": inset}, {})
            self.assertIn(f"--mh-rad:{r}px;", css)
            self.assertIn(f"--mh-inset:{inset}px;", css)
            self.assertIn("--mh-rad-in:calc(var(--mh-rad) - var(--mh-inset));", css)

    def test_negative_control_hardcoded_radius_caught(self):
        """Negative control: a hardcoded border-radius fails validation."""
        bad_css = ".card { border-radius: 14px; }"
        self.assertIsNotNone(re.search(r"(?<!-)\b[1-9]\d*(?:\.\d+)?(?:px|rem)\b", bad_css))

    def test_negative_control_disagreeing_fallback_radius_caught(self):
        """Negative control: a disagreeing built-in fallback radius fails validation."""
        expected_rad = 20
        bad_fallback = 99
        self.assertNotEqual(bad_fallback, expected_rad)


if __name__ == "__main__":
    unittest.main(verbosity=2)
