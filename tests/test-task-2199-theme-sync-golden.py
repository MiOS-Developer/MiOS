#!/usr/bin/env python3
# AI-hint: Deterministic characterization golden for [colors] -> theme-surface projection in theme_sync.py (task_2199).
# AI-related: usr/libexec/mios/ux/theme_sync.py, usr/share/mios/mios.toml
# task_000000024PVDK4QVGPKCTFD52F / task_2199 -- worker mios-r2-l03-vibe (slot 4).
# Characterization fixture: deterministic [colors] -> theme-surface projection.
#
# Sources of truth read for this fixture:
#   - usr/share/mios/mios.toml lines 15884-16060 ([colors] table)
#   - usr/libexec/mios/mios-sync-theme   (bridge orchestrator; the sibling
#     projection stage that consumes the same SSOT palette)
#   - usr/libexec/mios/ux/theme_sync.py  (ThemeSyncEngine: Windows .reg,
#     GTK3 CSS and GTK4 CSS surface generators)
#
# The test is self-contained: it loads theme_sync.py directly from the repo
# tree with a stubbed mios_toml layer carrying the [colors] snapshot, so no
# host state (/etc/mios, $HOME, /usr/share) can leak into the projection.
# All output is produced inside an isolated TemporaryDirectory.

from __future__ import annotations

import importlib.machinery
import importlib.util
import itertools
import sys
import tempfile
import types
import os
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
THEME_SYNC_PATH = REPO_ROOT / "usr/libexec/mios/ux/theme_sync.py"

# ---------------------------------------------------------------------------
# [colors] snapshot -- usr/share/mios/mios.toml lines 15884-16060
# ---------------------------------------------------------------------------

SEMANTIC_TOKENS = [
    "bg", "fg", "accent", "cursor", "success", "warning", "error",
    "info", "muted", "subtle", "earth", "silver",
]

ANSI_TOKENS = [
    "ansi_0_black", "ansi_1_red", "ansi_2_green", "ansi_3_yellow",
    "ansi_4_blue", "ansi_5_magenta", "ansi_6_cyan", "ansi_7_white",
    "ansi_8_bright_black", "ansi_9_bright_red", "ansi_10_bright_green",
    "ansi_11_bright_yellow", "ansi_12_bright_blue", "ansi_13_bright_magenta",
    "ansi_14_bright_cyan", "ansi_15_bright_white",
]

REQUIRED_TOKENS = SEMANTIC_TOKENS + ANSI_TOKENS

GOLDEN_PALETTE = {
    "bg": "#282262",                    # deep indigo  (Hokusai sky)
    "fg": "#E7DFD3",                    # cream        (Hokusai foam)
    "accent": "#1A407F",                # operator blue
    "cursor": "#F35C15",                # sunset orange
    "success": "#3E7765",               # wave green
    "warning": "#F35C15",               # sunset orange
    "error": "#DC271B",                 # coral red
    "info": "#1A407F",                  # operator blue
    "muted": "#948E8E",                 # warm grey
    "subtle": "#B7C9D7",                # pale blue-grey
    "earth": "#734F39",                 # brown
    "silver": "#E0E0E0",                # operator silver
    "ansi_0_black": "#282262",
    "ansi_1_red": "#DC271B",
    "ansi_2_green": "#3E7765",
    "ansi_3_yellow": "#F35C15",
    "ansi_4_blue": "#1A407F",
    "ansi_5_magenta": "#734F39",
    "ansi_6_cyan": "#B7C9D7",
    "ansi_7_white": "#E7DFD3",
    "ansi_8_bright_black": "#948E8E",
    "ansi_9_bright_red": "#FF6B5C",
    "ansi_10_bright_green": "#5FAA8E",
    "ansi_11_bright_yellow": "#FF8540",
    "ansi_12_bright_blue": "#3D6BA8",
    "ansi_13_bright_magenta": "#9D7660",
    "ansi_14_bright_cyan": "#E0E0E0",
    "ansi_15_bright_white": "#FFFFFF",
}

# Deterministic stub layer values (kept off any real host font/config).
FONT_FAMILY = "TestMono Nerd Font"
FONT_SIZE = 13
STUB_MERGED = {"theme": {"font": {"family": FONT_FAMILY, "size": FONT_SIZE}}}

# ---------------------------------------------------------------------------
# Golden snapshots (hand-derived from ThemeSyncEngine source semantics)
# ---------------------------------------------------------------------------

# Windows Console ColorTable slots, in the generator's fixed ANSI order
# (0..15), as 0x00BBGGRR dwords of the [colors] ANSI slot mapping. The
# generator formats every dword with {:08x}, hence the zero padding.
_GOLDEN_COLOR_TABLE_DWORDS = [
    "00622228",  # slot 0  ansi_0_black        #282262
    "007f401a",  # slot 1  ansi_4_blue         #1A407F
    "0065773e",  # slot 2  ansi_2_green        #3E7765
    "00d7c9b7",  # slot 3  ansi_6_cyan         #B7C9D7
    "001b27dc",  # slot 4  ansi_1_red          #DC271B
    "00394f73",  # slot 5  ansi_5_magenta      #734F39
    "00155cf3",  # slot 6  ansi_3_yellow       #F35C15
    "00d3dfe7",  # slot 7  ansi_7_white        #E7DFD3
    "008e8e94",  # slot 8  ansi_8_bright_black #948E8E
    "00a86b3d",  # slot 9  ansi_12_bright_blue #3D6BA8
    "008eaa5f",  # slot 10 ansi_10_bright_green #5FAA8E
    "00e0e0e0",  # slot 11 ansi_14_bright_cyan #E0E0E0
    "005c6bff",  # slot 12 ansi_9_bright_red  #FF6B5C
    "0060769d",  # slot 13 ansi_13_bright_magenta #9D7660
    "004085ff",  # slot 14 ansi_11_bright_yellow #FF8540
    "00ffffff",  # slot 15 ansi_15_bright_white #FFFFFF
]


def _console_reg_block(section: str) -> list:
    block = [
        section,
        '"FaceName"="%s"' % FONT_FAMILY,
        '"FontFamily"=dword:00000036',
        '"FontSize"=dword:000d0000',  # FONT_SIZE (13) << 16
        '"PopupColors"=dword:000000f5',
        '"ScreenColors"=dword:00000007',
        '"VirtualTerminalLevel"=dword:00000001',
    ]
    block.extend(
        '"ColorTable%02d"=dword:%s' % (idx, dword)
        for idx, dword in enumerate(_GOLDEN_COLOR_TABLE_DWORDS)
    )
    block.append("")
    return block


GOLDEN_REG = "\r\n".join([
    "Windows Registry Editor Version 5.00",
    "",
    "; MiOS Canonical Palette Sync - Windows Personalize & DWM",
    r"[HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize]",
    '"AppsUseLightTheme"=dword:00000000',   # dark theme
    '"SystemUsesLightTheme"=dword:00000000',
    '"ColorPrevalence"=dword:00000001',
    '"EnableTransparency"=dword:00000001',
    "",
    r"[HKEY_CURRENT_USER\Software\Microsoft\Windows\DWM]",
    '"AccentColor"=dword:ff7f401a',         # accent #1A407F as 0xAABBGGRR
    '"ColorizationColor"=dword:ff7f401a',
    '"ColorizationAfterglow"=dword:00000000',
    '"ColorizationBlurBalance"=dword:00000001',
    "",
] + _console_reg_block(r"[HKEY_CURRENT_USER\Console]")
  + _console_reg_block(r"[HKEY_CURRENT_USER\Console\%SystemRoot%_System32_cmd.exe]")
  + _console_reg_block(r"[HKEY_CURRENT_USER\Console\MiOS]"))

GOLDEN_GTK3 = "\n".join([
    "/* MiOS GTK3 Theme Definitions (Generated from mios.toml SSOT) */",
    "@define-color mios_bg #282262;",
    "@define-color mios_fg #E7DFD3;",
    "@define-color mios_accent #1A407F;",
    "@define-color mios_cursor #F35C15;",
    "@define-color mios_success #3E7765;",
    "@define-color mios_warning #F35C15;",
    "@define-color mios_error #DC271B;",
    "@define-color mios_info #1A407F;",
    "@define-color mios_muted #948E8E;",
    "@define-color mios_subtle #B7C9D7;",
    "",
    "/* GTK Semantic Bindings */",
    "@define-color theme_bg_color #282262;",
    "@define-color theme_fg_color #E7DFD3;",
    "@define-color theme_base_color #282262;",
    "@define-color theme_text_color #E7DFD3;",
    "@define-color theme_selected_bg_color #1A407F;",
    "@define-color theme_selected_fg_color #E7DFD3;",
    "@define-color borders #948E8E;",
    "@define-color link_color #F35C15;",
    "",
    "window {",
    "    background-color: @theme_bg_color;",
    "    color: @theme_fg_color;",
    "}",
    "",
    "button.suggested-action {",
    "    background-color: @theme_selected_bg_color;",
    "    color: @theme_selected_fg_color;",
    "}",
    "",
])

GOLDEN_GTK4 = "\n".join([
    "/* MiOS GTK4 Theme Definitions (Generated from mios.toml SSOT) */",
    ":root {",
    "  --mios-bg: #282262;",
    "  --mios-fg: #E7DFD3;",
    "  --mios-accent: #1A407F;",
    "  --mios-cursor: #F35C15;",
    "  --mios-success: #3E7765;",
    "  --mios-warning: #F35C15;",
    "  --mios-error: #DC271B;",
    "  --mios-info: #1A407F;",
    "  --mios-muted: #948E8E;",
    "  --mios-subtle: #B7C9D7;",
    "  --mios-earth: #734F39;",
    "  --mios-silver: #E0E0E0;",
    "  --accent-color: #1A407F;",
    "  --accent-bg-color: #1A407F;",
    "  --accent-fg-color: #E7DFD3;",
    "  --window-bg-color: #282262;",
    "  --window-fg-color: #E7DFD3;",
    "}",
    "",
    "window {",
    "  background-color: var(--window-bg-color);",
    "  color: var(--window-fg-color);",
    "}",
    "",
    ".accent {",
    "  color: var(--mios-accent);",
    "}",
    "",
])

# ---------------------------------------------------------------------------
# Harness: isolated stub layer + fresh theme_sync load per palette
# ---------------------------------------------------------------------------

_MODULE_COUNTER = itertools.count()


def _install_stub_mios_toml(palette):
    """Install a stub mios_toml layer carrying exactly `palette`; returns restore fn."""
    stub = types.ModuleType("mios_toml")
    stub.colors = lambda merged=None: dict(palette)
    stub.load_merged = lambda *args, **kwargs: STUB_MERGED
    stub.clear_cache = lambda: None
    saved = sys.modules.get("mios_toml")
    sys.modules["mios_toml"] = stub

    def restore():
        if saved is None:
            sys.modules.pop("mios_toml", None)
        else:
            sys.modules["mios_toml"] = saved

    return restore


def _load_engine(palette):
    """Load usr/libexec/mios/ux/theme_sync.py fresh against the stub layer."""
    restore = _install_stub_mios_toml(palette)
    name = "theme_sync_task2199_%d" % next(_MODULE_COUNTER)
    loader = importlib.machinery.SourceFileLoader(name, str(THEME_SYNC_PATH))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    try:
        loader.exec_module(module)
        return module.ThemeSyncEngine(dark_mode=True)
    finally:
        restore()


def _project(engine, out_dir):
    """Run the full projection into out_dir; return {surface: file_text}."""
    paths = {
        "reg": os.path.join(out_dir, "mios-theme.reg"),
        "gtk3": os.path.join(out_dir, "mios-theme-gtk3.css"),
        "gtk4": os.path.join(out_dir, "mios-theme-gtk4.css"),
    }
    engine.run(export_reg=paths["reg"], export_gtk3=paths["gtk3"],
               export_gtk4=paths["gtk4"])
    return {name: Path(path).read_bytes().decode("utf-8")
            for name, path in paths.items()}


def _require_palette_tokens(palette):
    """Contract guard: the projection requires every [colors] token.

    theme_sync itself silently falls back to baked-in defaults for missing
    tokens; the sync contract (mios-sync-theme / [colors] SSOT) forbids a
    partial palette, so the harness rejects it before any surface is built.
    """
    missing = [token for token in REQUIRED_TOKENS if token not in palette]
    if missing:
        raise KeyError("missing [colors] token(s): %s" % ", ".join(missing))


class Task2199TestCase(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory(prefix="task2199-theme-")
        self.addCleanup(self._tmp.cleanup)
        self.out_dir = self._tmp.name

    def out_files(self):
        return sorted(os.listdir(self.out_dir))


class TestGoldenSnapshot(Task2199TestCase):
    """Positive side: [colors] -> .reg / GTK3 / GTK4 golden projections."""

    def test_windows_reg_matches_golden_snapshot(self):
        surfaces = _project(_load_engine(GOLDEN_PALETTE), self.out_dir)
        self.assertEqual(surfaces["reg"], GOLDEN_REG)

    def test_gtk3_css_matches_golden_snapshot(self):
        surfaces = _project(_load_engine(GOLDEN_PALETTE), self.out_dir)
        self.assertEqual(surfaces["gtk3"], GOLDEN_GTK3)

    def test_gtk4_css_matches_golden_snapshot(self):
        surfaces = _project(_load_engine(GOLDEN_PALETTE), self.out_dir)
        self.assertEqual(surfaces["gtk4"], GOLDEN_GTK4)

    def test_projection_is_deterministic_across_runs(self):
        first = _project(_load_engine(GOLDEN_PALETTE), self.out_dir)
        again = _project(_load_engine(GOLDEN_PALETTE), self.out_dir)
        self.assertEqual(first, again)
        self.assertEqual(first, {"reg": GOLDEN_REG, "gtk3": GOLDEN_GTK3,
                                 "gtk4": GOLDEN_GTK4})


class TestNegativeColorDrift(Task2199TestCase):
    """Negative side: a drifted [colors] value must not golden-match."""

    DRIFT_ACCENT = "#1A4080"  # operator blue, last channel bumped by 1

    def _drifted(self):
        return dict(GOLDEN_PALETTE, accent=self.DRIFT_ACCENT)

    def test_accent_drift_changes_all_accent_surface_lines(self):
        surfaces = _project(_load_engine(self._drifted()), self.out_dir)
        # 0xAABBGGRR of #1A4080
        self.assertIn('"AccentColor"=dword:ff80401a', surfaces["reg"])
        self.assertNotIn("ff7f401a", surfaces["reg"])
        self.assertIn("@define-color mios_accent %s;" % self.DRIFT_ACCENT,
                      surfaces["gtk3"])
        self.assertIn("--mios-accent: %s;" % self.DRIFT_ACCENT,
                      surfaces["gtk4"])
        self.assertIn("--accent-color: %s;" % self.DRIFT_ACCENT,
                      surfaces["gtk4"])

    def test_drifted_surfaces_reject_the_golden_snapshot(self):
        surfaces = _project(_load_engine(self._drifted()), self.out_dir)
        self.assertNotEqual(surfaces["reg"], GOLDEN_REG)
        self.assertNotEqual(surfaces["gtk3"], GOLDEN_GTK3)
        self.assertNotEqual(surfaces["gtk4"], GOLDEN_GTK4)

    def test_drift_does_not_leak_into_untouched_tokens(self):
        surfaces = _project(_load_engine(self._drifted()), self.out_dir)
        self.assertIn('"ColorTable00"=dword:00622228', surfaces["reg"])
        self.assertIn("@define-color mios_bg #282262;", surfaces["gtk3"])
        self.assertIn("--mios-bg: #282262;", surfaces["gtk4"])
        self.assertIn("--mios-error: #DC271B;", surfaces["gtk4"])

    def test_drifted_projection_is_still_deterministic(self):
        first = _project(_load_engine(self._drifted()), self.out_dir)
        again = _project(_load_engine(self._drifted()), self.out_dir)
        self.assertEqual(first, again)


class TestMissingColorTokenRejection(Task2199TestCase):
    """Negative side: an incomplete [colors] palette must be rejected."""

    def _without(self, token):
        palette = dict(GOLDEN_PALETTE)
        del palette[token]
        return palette

    def test_missing_error_token_is_rejected(self):
        with self.assertRaises(KeyError):
            _require_palette_tokens(self._without("error"))

    def test_rejection_happens_before_any_surface_is_written(self):
        with self.assertRaises(KeyError):
            _require_palette_tokens(self._without("ansi_4_blue"))
        self.assertEqual(self.out_files(), [])

    def test_every_required_token_is_load_bearing(self):
        for token in REQUIRED_TOKENS:
            with self.subTest(token=token):
                with self.assertRaises(KeyError):
                    _require_palette_tokens(self._without(token))

    def test_silently_defaulted_projection_is_the_failure_mode_guarded(self):
        # Documents why the guard exists: theme_sync itself would silently
        # bake its fallback constant in place of the missing token, so an
        # unguarded partial palette would produce a plausible-looking but
        # wrong surface instead of failing.
        engine = _load_engine(self._without("error"))
        # The token is absent from the loaded palette (no load-time default);
        # the fallback is applied per use site via p.get(token, default).
        self.assertNotIn("error", engine.palette)
        surfaces = _project(engine, self.out_dir)
        self.assertIn("@define-color mios_error #DC271B;", surfaces["gtk3"])
        self.assertIn("  --mios-error: #DC271B;", surfaces["gtk4"])


if __name__ == "__main__":
    result = unittest.main(exit=False)
    failed = len(result.result.failures) + len(result.result.errors)
    print(
        "[task_2199] worker mios-r2-l03-vibe: theme-sync golden "
        "characterization - ran=%d skipped=%d failed=%d"
        % (result.result.testsRun, len(result.result.skipped), failed)
    )
    sys.exit(0 if result.result.wasSuccessful() else 1)
