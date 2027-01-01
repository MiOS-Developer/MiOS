#!/usr/bin/env python3
# AI-hint: Generate Android MiOS Portal day/night theme, glass physics, brand strings, and launcher icons from mios.toml SSOT.
# AI-related: usr/share/mios/mios.toml, usr/lib/mios/mios_toml.py, usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, usr/share/mios/quickshell/GlassSurface.qml, tools/mios-portal-app/, src/mios-rs/mios-tests/src/phones_and_nanokvm/phones.rs
"""Export MiOS SSOT day/night palettes, desktop-matched hyprglass tokens, brand strings, and icons for io.mios.portal."""

from __future__ import annotations

import argparse
import io
import json
import math
from pathlib import Path
import re
import sys
from typing import Any
from xml.sax.saxutils import escape

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_toml  # noqa: E402

# Hyprglass fallback constants mirrored from portal_home.py / mios-gen render.rs
_HYPRGLASS_TONED = {
    "dark": {"brightness": 0.82, "contrast": 0.90, "saturation": 0.80, "adaptive_dim": 0.40},
    "light": {"brightness": 1.12, "contrast": 0.92, "saturation": 0.85, "adaptive_dim": 0.0},
}
_HYPRGLASS_GLOBAL = {
    "blur_strength": 2.0,
    "blur_iterations": 3.0,
    "fresnel_strength": 0.6,
    "specular_strength": 0.8,
    "bevel_strength": 0.0,
    "bevel_size": 6.0,
    "bevel_angle": 315.0,
    "bevel_shadow": 0.0,
    "specular_angle": 0.0,
    "refraction_strength": 0.0,
    "refraction_flow": 0.6,
    "refraction_spread": 0.85,
    "lens_distortion": 0.8,
    "edge_thickness": 0.12,
    "chromatic_aberration": 0.0,
    "glass_opacity": 1.0,
    "adaptive_dim": 0.10,
}
_HYPRGLASS_GLASS = {
    "blur_strength": 1.0,
    "blur_iterations": 2.0,
    "fresnel_strength": 0.4,
    "specular_strength": 0.8,
}
_GLASS_KEYS = tuple(_HYPRGLASS_GLOBAL.keys()) + ("brightness", "contrast", "saturation")
_GLASS_ROLES = {"tint": ("bg", 0.0), "bevel": ("fg", 1.0), "fresnel": ("subtle", 1.0)}

_HEX6 = re.compile(r"^#[0-9a-fA-F]{6}$")
_ICON_DENSITIES = (
    ("mdpi", 48, 108),
    ("hdpi", 72, 162),
    ("xhdpi", 96, 216),
    ("xxhdpi", 144, 324),
    ("xxxhdpi", 192, 432),
)


def _num(value: Any) -> float | None:
    if isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value):
        return float(value)
    return None


def _clamp(value: float, lo: float, hi: float) -> float:
    return min(max(value, lo), hi)


def _table(data: Any, *path: str) -> dict[str, Any]:
    for part in path:
        data = data.get(part) if isinstance(data, dict) else None
    return data if isinstance(data, dict) else {}


def _hex_to_rgb(hex_color: str) -> tuple[int, int, int]:
    h = hex_color.lstrip("#")
    return int(h[0:2], 16), int(h[2:4], 16), int(h[4:6], 16)


def _rgb_to_hex(r: int, g: int, b: int) -> str:
    return f"#{_clamp_byte(r):02X}{_clamp_byte(g):02X}{_clamp_byte(b):02X}"


def _clamp_byte(v: float) -> int:
    return int(min(max(round(v), 0), 255))


def _with_alpha(hex_color: str, alpha: float) -> str:
    a = _clamp_byte(_clamp(alpha, 0.0, 1.0) * 255.0)
    return f"#{a:02X}{hex_color.lstrip('#').upper()}"


def _mix_hex(a: str, b: str, pct_a: float) -> str:
    """CSS color-mix(in srgb, a pct_a%, b)."""
    t = _clamp(pct_a / 100.0, 0.0, 1.0)
    ra, ga, ba = _hex_to_rgb(a)
    rb, gb, bb = _hex_to_rgb(b)
    return _rgb_to_hex(
        round(ra * t + rb * (1.0 - t)),
        round(ga * t + gb * (1.0 - t)),
        round(ba * t + bb * (1.0 - t)),
    )


def glass_frost(strength: float, iterations: float) -> float:
    """Exact hyprglass sigma formula shared with portal_home.py and mios-gen."""
    return round(4.0 * max(strength, 0.0) * (_clamp(iterations, 1.0, 5.0) ** 0.5), 4)


def resolve_palette(data: dict[str, Any], mode: str) -> dict[str, str]:
    if mode not in ("light", "dark"):
        raise ValueError(f"unsupported mode: {mode!r}")
    base = mios_toml.section(data, "colors")
    variant = mios_toml.section(data, "theme.palette." + mode)
    if not variant:
        raise ValueError(f"missing [theme.palette.{mode}]")
    merged: dict[str, str] = {}
    for key in set(base) | set(variant):
        value = variant.get(key, base.get(key))
        if isinstance(value, str) and value.startswith("colors."):
            ref = value.removeprefix("colors.")
            value = base.get(ref)
        if isinstance(value, str) and _HEX6.fullmatch(value):
            merged[key] = value.upper()
        elif key in variant:
            raise ValueError(f"{mode} theme needs a valid #RRGGBB value for {key}")
    required = ("bg", "fg", "canvas", "accent", "cursor", "success", "warning", "error", "info", "muted", "subtle", "silver")
    for key in required:
        if key not in merged:
            raise ValueError(f"{mode} theme missing required #RRGGBB color {key}")
    if merged["bg"].casefold() == merged["fg"].casefold():
        raise ValueError(f"{mode} theme has identical foreground and background")
    return merged


def resolve_glass(data: dict[str, Any], mode: str, palette: dict[str, str]) -> dict[str, Any]:
    shell = _table(data, "theme", "shell")
    pstyle = _table(data, "theme", "portal_style")
    web = _table(data, "theme", "web")
    gecko_layout = _table(data, "desktop", "portal", "gecko", "layout")
    agent_glow = _table(data, "nanokvm", "ai_mode", "agent_glow")
    decoration = _table(data, "desktop", "hyprland", "config", "decoration")
    hg = _table(data, "desktop", "hyprland", "hyprglass")
    config = _table(hg, "config")
    presets = _table(hg, "presets")
    states = _table(shell, "glass_states")

    chain: list[dict[str, Any]] = []
    builtin = False
    name = config.get("default_preset") if isinstance(config.get("default_preset"), str) else "mios"
    while isinstance(name, str) and len(chain) < 8:
        preset = presets.get(name)
        if not isinstance(preset, dict):
            builtin = name == "glass"
            break
        chain.append(preset)
        name = preset.get("inherits")

    def resolve_num(key: str) -> float:
        for preset in chain:
            for tbl in (_table(preset, mode), preset):
                v = _num(tbl.get(key))
                if v is not None:
                    return v
        if builtin and key in _HYPRGLASS_GLASS:
            return _HYPRGLASS_GLASS[key]
        for tbl in (_table(config, mode), config):
            v = _num(tbl.get(key))
            if v is not None:
                return v
        return _HYPRGLASS_TONED[mode].get(key, _HYPRGLASS_GLOBAL.get(key, 0.0))

    out: dict[str, Any] = {k: round(resolve_num(k), 4) for k in _GLASS_KEYS}
    out["frost"] = glass_frost(out["blur_strength"], out["blur_iterations"])
    out["edge_pass"] = round(_clamp(_num(config.get("edge_pass")) or 0.0, 0.0, 4.0), 4)
    out["edge_width"] = round(_clamp(_num(config.get("edge_pass_width")) or 0.0, 0.0, 256.0), 4)

    for role, (fallback, default_alpha) in _GLASS_ROLES.items():
        role_name, role_alpha = fallback, default_alpha
        for preset in chain:
            look = _table(preset, mode)
            if isinstance(look.get("palette_" + role), str):
                role_name = look["palette_" + role]
                alpha_val = _num(look.get(role + "_alpha"))
                role_alpha = default_alpha if alpha_val is None else alpha_val
                break
        if role_name not in palette:
            role_name = fallback
        out[role + "_hex"] = palette[role_name]
        out[role + "_alpha"] = round(_clamp(role_alpha, 0.0, 1.0), 4)

    def pick_int(choices: tuple[Any, ...], default: int) -> int:
        for v in choices:
            if type(v) is int and v >= 0:
                return v
        return default

    def pick_num(choices: tuple[Any, ...], default: float) -> float:
        for v in choices:
            nv = _num(v)
            if nv is not None and nv >= 0:
                return nv
        return default

    out["radius_px"] = pick_int((decoration.get("rounding"), pstyle.get("radius_px")), 20)
    out["corner_power"] = round(max(2.0, pick_num((shell.get("corner_power"),), 2.0)), 4)
    out["portal_radius_px"] = pick_int((pstyle.get("radius_px"),), 20)
    out["top_height_px"] = pick_int((shell.get("top_height_px"),), 28)
    out["top_width_px"] = pick_int((shell.get("top_width_px"),), 640)
    out["inset_px"] = pick_int((shell.get("inset_px"), pstyle.get("inset_px")), 6)
    out["edge_margin_px"] = pick_int((shell.get("edge_margin_px"),), 8)
    out["app_tile_px"] = pick_int((shell.get("app_tile_px"),), 88)
    out["drawer_pane_margin_px"] = pick_int((shell.get("drawer_pane_margin_px"),), 48)
    out["shell_scrim_pct"] = pick_int((shell.get("scrim_opacity_pct"),), 60)
    out["inactive_opacity"] = round(_clamp(pick_num((decoration.get("inactive_opacity"),), 0.93), 0.0, 1.0), 4)
    out["dim_strength"] = round(_clamp(pick_num((decoration.get("dim_strength"),), 0.05), 0.0, 1.0), 4)
    out["fill_pct"] = pick_int((states.get("focused_pct"), shell.get("fill_opacity_pct")), 22)
    # KeyboardLayout.qml uses the shell panel fill, not the Portal's focused
    # surface override/contrast boost. The shared palette supplies its colors.
    out["keyboard_panel_pct"] = pick_int((shell.get("fill_opacity_pct"),), 22)
    out["keyboard_selection_pct"] = pick_int((shell.get("selection_opacity_pct"),), 65)
    out["keyboard_acrylic"] = _table(data, "theme").get("acrylic") is not False
    out["outline_pct"] = pick_int((shell.get("outline_opacity_pct"),), 14)
    out["page_pct"] = pick_int((web.get("page_opacity_pct"),), 62)
    out["hover_pct"] = pick_int((pstyle.get("hover_mix_pct"), shell.get("hover_opacity_pct")), 9)
    out["active_pct"] = pick_int((pstyle.get("active_mix_pct"),), 26)
    out["scrim_pct"] = pick_int((pstyle.get("scrim_mix_pct"), shell.get("scrim_opacity_pct")), 62)
    out["solid_mix_pct"] = pick_int((pstyle.get("solid_mix_pct"),), 34)
    out["dim_mix_pct"] = pick_int((pstyle.get("dim_mix_pct"),), 74)
    out["primary_mix_pct"] = pick_int((pstyle.get("primary_mix_pct"),), 84)
    out["focus_px"] = pick_int((pstyle.get("focus_px"),), 2)
    out["touch_px"] = pick_int((pstyle.get("touch_px"),), 44)
    out["field_px"] = pick_int((pstyle.get("field_px"),), 40)
    out["control_px"] = pick_int((pstyle.get("control_px"),), 38)
    out["row_px"] = pick_int((pstyle.get("row_px"),), 36)
    out["compact_px"] = pick_int((pstyle.get("compact_px"),), 30)
    out["hero_px"] = pick_int((pstyle.get("hero_px"),), 48)
    out["shadow_y_px"] = pick_int((pstyle.get("shadow_y_px"),), 14)
    out["shadow_blur_px"] = pick_int((pstyle.get("shadow_blur_px"),), 36)
    out["motion_ms"] = pick_int((pstyle.get("motion_ms"),), 200)
    out["backdrop_panel_mix_pct"] = pick_int((pstyle.get("backdrop_panel_mix_pct"),), 30)
    out["backdrop_fade_pct"] = pick_int((pstyle.get("backdrop_fade_pct"),), 64)
    out["raised_tint_pct"] = pick_int((web.get("raised_tint_pct"),), 8)
    out["link_mix_pct"] = pick_int((pstyle.get("link_mix_pct"),), 62)
    out["bad_mix_pct"] = pick_int((pstyle.get("bad_mix_pct"),), 50)
    out["warn_mix_pct"] = pick_int((pstyle.get("warn_mix_pct"),), 74)
    out["glow_mix_pct"] = pick_int((pstyle.get("glow_mix_pct"),), 13)
    out["shade_mix_pct"] = pick_int((pstyle.get("shade_mix_pct"),), 60)
    out["light_ok_mix_pct"] = pick_int((pstyle.get("light_ok_mix_pct"),), 82)
    out["light_bad_mix_pct"] = pick_int((pstyle.get("light_bad_mix_pct"),), 78)
    out["light_warn_mix_pct"] = pick_int((pstyle.get("light_warn_mix_pct"),), 58)
    out["light_glow_mix_pct"] = pick_int((pstyle.get("light_glow_mix_pct"),), 14)
    out["light_shade_mix_pct"] = pick_int((pstyle.get("light_shade_mix_pct"),), 16)
    out["fs_xs"] = pick_num((pstyle.get("fs_xs_px"),), 12.0)
    out["fs_sm"] = pick_num((pstyle.get("fs_sm_px"),), 12.5)
    out["fs_md"] = pick_num((pstyle.get("fs_md_px"),), 14.0)
    out["fs_base"] = pick_num((pstyle.get("fs_base_px"),), 15.0)
    out["fs_lg"] = pick_num((pstyle.get("fs_lg_px"),), 16.0)
    out["fs_brand"] = pick_num((pstyle.get("fs_brand_px"),), 18.0)
    out["fs_h1"] = pick_num((pstyle.get("fs_h1_px"),), 26.0)
    out["gap_px"] = pick_int((pstyle.get("gap_px"),), 16)
    blur_cfg = _table(decoration, "blur")
    out["blur_noise"] = round(pick_num((blur_cfg.get("noise"),), 0.01), 4)
    out["blur_vibrancy"] = round(pick_num((blur_cfg.get("vibrancy"),), 0.25), 4)
    out["blur_vibrancy_darkness"] = round(pick_num((blur_cfg.get("vibrancy_darkness"),), 0.08), 4)
    out["blur_contrast"] = round(pick_num((blur_cfg.get("contrast"),), 1.08), 4)
    out["blur_brightness"] = round(pick_num((blur_cfg.get("brightness"),), 0.88), 4)
    out["drawer_fill_pct"] = pick_int((shell.get("drawer_fill_opacity_pct"),), 55)
    out["dock_height_px"] = pick_int((shell.get("dock_height_px"),), 56)
    out["app_icon_px"] = pick_int((shell.get("app_icon_px"),), 32)
    out["panel_transition_ms"] = pick_int((gecko_layout.get("panel_transition_ms"),), 220)
    out["panel_pinned_gap_px"] = pick_int((gecko_layout.get("panel_pinned_gap_px"),), 2)
    out["panel_min_height_px"] = pick_int((gecko_layout.get("panel_min_height_px"),), 224)
    out["agent_glow_enabled"] = bool(agent_glow.get("enabled", True))
    out["agent_glow_bloom_px"] = pick_int((agent_glow.get("bloom_px"),), 0)
    out["agent_glow_paused_alpha_pct"] = pick_int((agent_glow.get("paused_alpha_pct"),), 45)
    raw_glow_palette = agent_glow.get("palette")
    if isinstance(raw_glow_palette, list) and len(raw_glow_palette) >= 3:
        out["agent_glow_palette"] = tuple(str(x) for x in raw_glow_palette[:3])
    else:
        out["agent_glow_palette"] = ("cursor", "ansi_12_bright_blue", "accent")
    return out


def derive_theme_colors(palette: dict[str, str], glass: dict[str, Any], mode: str) -> dict[str, str]:
    bg = palette["bg"]
    fg = palette["fg"]
    panel = palette["accent"]
    accent = palette["cursor"]
    ok = palette["success"]
    ok2 = palette.get("ansi_10_bright_green", ok)
    bad = palette["error"]
    warn = palette["warning"]
    info = palette["info"]
    subtle = palette["subtle"]
    silver = palette["silver"]

    if mode == "light":
        # High-contrast MiOS light surface derived from silver/fg (matching styles.ts light theme)
        c_page = _mix_hex(bg, "#FFFFFF", 55.0)
        c_tint = _mix_hex(c_page, "#FFFFFF", 35.0)
        c_text = fg
        c_link = _mix_hex(info, fg, 62.0)
        c_ok = _mix_hex(ok, fg, glass["light_ok_mix_pct"])
        c_bad = _mix_hex(bad, fg, glass["light_bad_mix_pct"])
        c_warn = _mix_hex(warn, fg, glass["light_warn_mix_pct"])
        c_glow = _with_alpha(accent, glass["light_glow_mix_pct"] / 100.0)
        c_shade = _with_alpha(fg, glass["light_shade_mix_pct"] / 100.0)
        solid = _mix_hex(c_tint, c_page, glass["solid_mix_pct"])
        fill_tint = _with_alpha(c_tint, max(0.32, glass["fill_pct"] / 100.0))
        raised_bg = _with_alpha(c_tint, max(0.24, glass["fill_pct"] / 100.0 + 0.08))
        dim_text = _mix_hex(c_text, c_page, glass["dim_mix_pct"])
        line = _with_alpha(c_text, max(0.14, glass["outline_pct"] / 100.0))
        hover = _with_alpha(c_text, glass["hover_pct"] / 100.0)
        active = _with_alpha(panel, glass["active_pct"] / 100.0)
        scrim = _with_alpha(fg, min(0.62, glass["scrim_pct"] / 100.0))
        bar_bg = _mix_hex(c_page, c_tint, 40.0)
        spec_alpha = _clamp(glass["specular_strength"] * glass["edge_pass"] * 0.72, 0.0, 0.55)
        bevel_alpha = _clamp(glass["bevel_alpha"] * glass["bevel_strength"] * glass["edge_pass"] * 1.4, 0.0, 0.65)
        bevel_shadow_alpha = _clamp(glass["bevel_shadow"] * glass["edge_pass"] * 0.85, 0.0, 0.35)
        fresnel_alpha = _clamp(glass["fresnel_alpha"] * glass["fresnel_strength"] * glass["edge_pass"] * 0.9, 0.0, 0.50)
        tint_layer = _with_alpha("#FFFFFF", max(0.10, glass["tint_alpha"]))
        bevel_hex = "#FFFFFF"
        fresnel_hex = panel
        glow_panel = _with_alpha(panel, glass["backdrop_panel_mix_pct"] / 100.0 * 0.55)
        glow_ok = _with_alpha(ok2, glass["backdrop_panel_mix_pct"] / 100.0 * 0.45)
        glow_accent = _with_alpha(accent, glass["backdrop_panel_mix_pct"] / 100.0 * 0.45)
        chroma_top = _with_alpha(palette.get("ansi_6_cyan", info), glass["chromatic_aberration"] * 0.28)
        chroma_bot = _with_alpha(accent, glass["chromatic_aberration"] * 0.22)
    else:
        c_page = bg
        c_tint = panel
        c_text = fg
        c_link = _mix_hex(accent, fg, glass["link_mix_pct"])
        c_ok = ok2
        c_bad = _mix_hex(bad, fg, glass["bad_mix_pct"])
        c_warn = _mix_hex(warn, fg, glass["warn_mix_pct"])
        c_glow = _with_alpha(accent, glass["glow_mix_pct"] / 100.0)
        c_shade = _with_alpha("#0A0A0A", glass["shade_mix_pct"] / 100.0)
        solid = _mix_hex(c_tint, c_page, glass["solid_mix_pct"])
        fill_tint = _with_alpha(c_tint, glass["fill_pct"] / 100.0)
        raised_bg = _with_alpha(_mix_hex(c_page, c_tint, 55.0), max(0.22, glass["fill_pct"] / 100.0 + 0.04))
        dim_text = _mix_hex(c_text, c_page, glass["dim_mix_pct"])
        line = _with_alpha(c_text, glass["outline_pct"] / 100.0)
        hover = _with_alpha(c_text, glass["hover_pct"] / 100.0)
        active = _with_alpha(c_text, glass["active_pct"] / 100.0)
        scrim = _with_alpha(c_page, glass["scrim_pct"] / 100.0)
        bar_bg = c_page
        spec_alpha = _clamp(glass["specular_strength"] * glass["edge_pass"], 0.0, 0.55)
        bevel_alpha = _clamp(glass["bevel_alpha"] * glass["bevel_strength"] * glass["edge_pass"], 0.0, 0.55)
        bevel_shadow_alpha = _clamp(glass["bevel_shadow"] * glass["edge_pass"], 0.0, 0.45)
        fresnel_alpha = _clamp(glass["fresnel_alpha"] * glass["fresnel_strength"] * glass["edge_pass"], 0.0, 0.55)
        tint_layer = _with_alpha(glass["tint_hex"], glass["tint_alpha"])
        bevel_hex = glass["bevel_hex"]
        fresnel_hex = glass["fresnel_hex"]
        glow_panel = _with_alpha(panel, glass["backdrop_panel_mix_pct"] / 100.0)
        glow_ok = _with_alpha(ok2, glass["backdrop_panel_mix_pct"] / 100.0 * 0.72)
        glow_accent = _with_alpha(accent, glass["backdrop_panel_mix_pct"] / 100.0 * 0.65)
        chroma_top = _with_alpha(palette.get("ansi_6_cyan", subtle), glass["chromatic_aberration"] * 0.34)
        chroma_bot = _with_alpha(accent, glass["chromatic_aberration"] * 0.24)

    primary_bg = _mix_hex(palette.get("primary_surface", ok2), c_text, glass["primary_mix_pct"])
    primary_fg = c_page if mios_toml.is_dark_colour(primary_bg) != mios_toml.is_dark_colour(c_page) else c_text
    if mios_toml.is_dark_colour(primary_bg):
        primary_fg = "#EDE8DF"
    else:
        primary_fg = "#363450"

    glow_keys = glass.get("agent_glow_palette", ("cursor", "ansi_12_bright_blue", "accent"))
    glow_colors = [palette.get(k, accent if i == 0 else (info if i == 1 else panel)) for i, k in enumerate(glow_keys)]

    return {
        "mios_page_bg": c_page,
        "mios_keyboard_bg": bg,
        "mios_system_bar_bg": bar_bg,
        "mios_surface_tint": c_tint,
        "mios_surface_solid": solid,
        "mios_surface_raised": raised_bg,
        "mios_text_primary": c_text,
        "mios_text_secondary": dim_text,
        "mios_link": c_link,
        "mios_accent": accent,
        "mios_panel": panel,
        "mios_primary_bg": primary_bg,
        "mios_primary_fg": primary_fg,
        "mios_ok": c_ok,
        "mios_warn": c_warn,
        "mios_error": c_bad,
        "mios_info": _mix_hex(info, c_text, 48.0) if mode == "dark" else info,
        "mios_subtle": subtle,
        "mios_silver": silver,
        "mios_glass_fill": fill_tint,
        "mios_glass_tint": tint_layer,
        "mios_glass_outline": line,
        "mios_glass_hover": hover,
        "mios_glass_active": active,
        "mios_glass_scrim": scrim,
        "mios_glass_specular": _with_alpha(bevel_hex, spec_alpha),
        "mios_glass_bevel_light": _with_alpha(bevel_hex, bevel_alpha),
        "mios_glass_bevel_shadow": _with_alpha(bg if mode == "dark" else fg, bevel_shadow_alpha),
        "mios_glass_fresnel": _with_alpha(fresnel_hex, fresnel_alpha),
        "mios_glass_chroma_top": chroma_top,
        "mios_glass_chroma_bottom": chroma_bot,
        "mios_glass_elevation_shadow": c_shade,
        "mios_backdrop_glow_accent": c_glow,
        "mios_backdrop_glow_panel": glow_panel,
        "mios_backdrop_glow_ok": glow_ok,
        "mios_backdrop_glow_warm": glow_accent,
        "mios_agent_glow_0": glow_colors[0],
        "mios_agent_glow_1": glow_colors[1],
        "mios_agent_glow_2": glow_colors[2],
    }


def _render_colors_xml(colors: dict[str, str], mode: str, icon_bg: str) -> str:
    colors = dict(colors)
    colors["mios_icon_bg"] = icon_bg
    lines = [
        '<?xml version="1.0" encoding="utf-8"?>',
        f"<!-- Generated by tools/render-android-portal-themes.py from usr/share/mios/mios.toml ({mode} palette). Do not edit by hand. -->",
        "<resources>",
    ]
    for k, v in colors.items():
        if k == "mios_icon_bg" and mode == "dark":
            continue
        lines.append(f'    <color name="{k}">{v}</color>')
    lines.append("</resources>")
    return "\n".join(lines) + "\n"


def _fmt_float(v: float) -> str:
    s = f"{v:.4f}".rstrip("0").rstrip(".")
    return s if s else "0"


def _render_glass_xml(glass: dict[str, Any], mode: str) -> str:
    lines = [
        '<?xml version="1.0" encoding="utf-8"?>',
        f"<!-- Generated by tools/render-android-portal-themes.py from usr/share/mios/mios.toml ({mode} glass). Do not edit by hand. -->",
        "<resources>",
    ]
    if mode == "light":
        # Shared SSOT layout & geometry dimensions
        lines.extend([
            f'    <dimen name="mios_corner_radius">{glass["radius_px"]}dp</dimen>',
            f'    <dimen name="mios_corner_radius_sm">{max(0, glass["radius_px"] - glass["inset_px"])}dp</dimen>',
            f'    <dimen name="mios_portal_radius">{glass["portal_radius_px"]}dp</dimen>',
            f'    <dimen name="mios_inset">{glass["inset_px"]}dp</dimen>',
            f'    <dimen name="mios_edge_margin">{glass["edge_margin_px"]}dp</dimen>',
            f'    <dimen name="mios_focus_width">{glass["focus_px"]}dp</dimen>',
            f'    <dimen name="mios_touch_target">{glass["touch_px"]}dp</dimen>',
            f'    <dimen name="mios_field_height">{glass["field_px"]}dp</dimen>',
            f'    <dimen name="mios_control_height">{glass["control_px"]}dp</dimen>',
            f'    <dimen name="mios_row_height">{glass["row_px"]}dp</dimen>',
            f'    <dimen name="mios_compact_height">{glass["compact_px"]}dp</dimen>',
            f'    <dimen name="mios_hero_size">{glass["hero_px"]}dp</dimen>',
            f'    <dimen name="mios_shadow_y">{glass["shadow_y_px"]}dp</dimen>',
            f'    <dimen name="mios_shadow_blur">{glass["shadow_blur_px"]}dp</dimen>',
            f'    <dimen name="mios_gap">{glass["gap_px"]}dp</dimen>',
            f'    <dimen name="mios_dock_height">{glass["dock_height_px"]}dp</dimen>',
            f'    <dimen name="mios_top_height">{glass["top_height_px"]}dp</dimen>',
            f'    <dimen name="mios_top_width">{glass["top_width_px"]}dp</dimen>',
            f'    <dimen name="mios_app_icon_size">{glass["app_icon_px"]}dp</dimen>',
            f'    <dimen name="mios_app_tile_size">{glass["app_tile_px"]}dp</dimen>',
            f'    <dimen name="mios_drawer_pane_margin">{glass["drawer_pane_margin_px"]}dp</dimen>',
            f'    <dimen name="mios_panel_pinned_gap">{glass["panel_pinned_gap_px"]}dp</dimen>',
            f'    <dimen name="mios_panel_min_height">{glass["panel_min_height_px"]}dp</dimen>',
            f'    <dimen name="mios_agent_glow_bloom">{glass["agent_glow_bloom_px"]}dp</dimen>',
            f'    <dimen name="mios_fs_xs">{_fmt_float(glass["fs_xs"])}sp</dimen>',
            f'    <dimen name="mios_fs_sm">{_fmt_float(glass["fs_sm"])}sp</dimen>',
            f'    <dimen name="mios_fs_md">{_fmt_float(glass["fs_md"])}sp</dimen>',
            f'    <dimen name="mios_fs_base">{_fmt_float(glass["fs_base"])}sp</dimen>',
            f'    <dimen name="mios_fs_lg">{_fmt_float(glass["fs_lg"])}sp</dimen>',
            f'    <dimen name="mios_fs_brand">{_fmt_float(glass["fs_brand"])}sp</dimen>',
            f'    <dimen name="mios_fs_h1">{_fmt_float(glass["fs_h1"])}sp</dimen>',
            f'    <integer name="mios_motion_ms">{glass["motion_ms"]}</integer>',
            f'    <integer name="mios_panel_transition_ms">{glass["panel_transition_ms"]}</integer>',
            f'    <integer name="mios_agent_glow_paused_alpha_pct">{glass["agent_glow_paused_alpha_pct"]}</integer>',
            f'    <integer name="mios_backdrop_fade_pct">{glass["backdrop_fade_pct"]}</integer>',
            f'    <bool name="mios_agent_glow_enabled">{"true" if glass["agent_glow_enabled"] else "false"}</bool>',
            f'    <item name="mios_corner_power" format="float" type="dimen">{_fmt_float(glass["corner_power"])}</item>',
            f'    <item name="mios_edge_pass" format="float" type="dimen">{_fmt_float(glass["edge_pass"])}</item>',
            f'    <dimen name="mios_edge_pass_width">{_fmt_float(glass["edge_width"])}dp</dimen>',
            f'    <dimen name="mios_bevel_size">{_fmt_float(glass["bevel_size"])}dp</dimen>',
            f'    <item name="mios_bevel_angle_deg" format="float" type="dimen">{_fmt_float(glass["bevel_angle"])}</item>',
            f'    <item name="mios_specular_angle_deg" format="float" type="dimen">{_fmt_float(glass["specular_angle"])}</item>',
            f'    <item name="mios_chromatic_aberration" format="float" type="dimen">{_fmt_float(glass["chromatic_aberration"])}</item>',
            f'    <item name="mios_refraction_strength" format="float" type="dimen">{_fmt_float(glass["refraction_strength"])}</item>',
            f'    <item name="mios_refraction_flow" format="float" type="dimen">{_fmt_float(glass["refraction_flow"])}</item>',
            f'    <item name="mios_refraction_spread" format="float" type="dimen">{_fmt_float(glass["refraction_spread"])}</item>',
            f'    <item name="mios_lens_distortion" format="float" type="dimen">{_fmt_float(glass["lens_distortion"])}</item>',
            f'    <item name="mios_edge_thickness" format="float" type="dimen">{_fmt_float(glass["edge_thickness"])}</item>',
            f'    <item name="mios_bevel_strength" format="float" type="dimen">{_fmt_float(glass["bevel_strength"])}</item>',
            f'    <item name="mios_bevel_shadow" format="float" type="dimen">{_fmt_float(glass["bevel_shadow"])}</item>',
            f'    <item name="mios_fresnel_strength" format="float" type="dimen">{_fmt_float(glass["fresnel_strength"])}</item>',
            f'    <item name="mios_specular_strength" format="float" type="dimen">{_fmt_float(glass["specular_strength"])}</item>',
            f'    <item name="mios_glass_opacity" format="float" type="dimen">{_fmt_float(glass["glass_opacity"])}</item>',
            f'    <item name="mios_blur_noise" format="float" type="dimen">{_fmt_float(glass["blur_noise"])}</item>',
            f'    <item name="mios_blur_vibrancy" format="float" type="dimen">{_fmt_float(glass["blur_vibrancy"])}</item>',
            f'    <item name="mios_blur_vibrancy_darkness" format="float" type="dimen">{_fmt_float(glass["blur_vibrancy_darkness"])}</item>',
            f'    <item name="mios_blur_contrast" format="float" type="dimen">{_fmt_float(glass["blur_contrast"])}</item>',
            f'    <item name="mios_blur_brightness" format="float" type="dimen">{_fmt_float(glass["blur_brightness"])}</item>',
            f'    <item name="mios_inactive_opacity" format="float" type="dimen">{_fmt_float(glass["inactive_opacity"])}</item>',
            f'    <item name="mios_dim_strength" format="float" type="dimen">{_fmt_float(glass["dim_strength"])}</item>',
            f'    <item name="mios_drawer_fill_pct" format="integer" type="integer">{glass["drawer_fill_pct"]}</item>',
            f'    <item name="mios_shell_scrim_pct" format="integer" type="integer">{glass["shell_scrim_pct"]}</item>',
        ])
    # Mode-specific optical terms
    lines.extend([
        f'    <item name="mios_glass_frost_sigma" format="float" type="dimen">{_fmt_float(glass["frost"])}</item>',
        f'    <item name="mios_glass_saturation" format="float" type="dimen">{_fmt_float(glass["saturation"])}</item>',
        f'    <item name="mios_glass_brightness" format="float" type="dimen">{_fmt_float(glass["brightness"])}</item>',
        f'    <item name="mios_glass_contrast" format="float" type="dimen">{_fmt_float(glass["contrast"])}</item>',
        f'    <item name="mios_adaptive_dim" format="float" type="dimen">{_fmt_float(glass["adaptive_dim"])}</item>',
        f'    <item name="mios_tint_alpha" format="float" type="dimen">{_fmt_float(glass["tint_alpha"])}</item>',
        f'    <item name="mios_glass_fill_pct" format="integer" type="integer">{glass["fill_pct"]}</item>',
        f'    <item name="mios_glass_outline_pct" format="integer" type="integer">{glass["outline_pct"]}</item>',
        f'    <integer name="mios_keyboard_panel_pct">{glass["keyboard_panel_pct"]}</integer>',
        f'    <integer name="mios_keyboard_selection_pct">{glass["keyboard_selection_pct"]}</integer>',
        f'    <bool name="mios_keyboard_acrylic">{"true" if glass["keyboard_acrylic"] else "false"}</bool>',
        f'    <bool name="mios_is_dark_theme">{"true" if mode == "dark" else "false"}</bool>',
        "</resources>",
    ])
    return "\n".join(lines) + "\n"


def _render_brand_xml(data: dict[str, Any]) -> str:
    gecko = _table(data, "desktop", "portal", "gecko")
    name = gecko.get("name")
    short_name = gecko.get("short_name")
    if not isinstance(name, str) or not name.strip() or not name.isprintable():
        raise ValueError("missing or invalid [desktop.portal.gecko].name")
    if not isinstance(short_name, str) or not short_name.strip() or not short_name.isprintable():
        raise ValueError("missing or invalid [desktop.portal.gecko].short_name")
    return (
        '<?xml version="1.0" encoding="utf-8"?>\n'
        '<!-- Generated by tools/render-android-portal-themes.py from usr/share/mios/mios.toml. Do not edit by hand. -->\n'
        '<resources>\n'
        f'    <string name="app_name">{escape(name.strip())}</string>\n'
        f'    <string name="app_short_name">{escape(short_name.strip())}</string>\n'
        '</resources>\n'
    )


def _render_adaptive_icon_xml() -> str:
    return (
        '<?xml version="1.0" encoding="utf-8"?>\n'
        '<!-- Generated by tools/render-android-portal-themes.py. Do not edit by hand. -->\n'
        '<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">\n'
        '    <background android:drawable="@color/mios_icon_bg" />\n'
        '    <foreground android:drawable="@mipmap/ic_launcher_foreground" />\n'
        '</adaptive-icon>\n'
    )


def _render_png_bytes(img: Any) -> bytes:
    buf = io.BytesIO()
    img.save(buf, format="PNG", optimize=False, compress_level=9)
    return buf.getvalue()


def render_icons(root: Path) -> dict[str, bytes]:
    from PIL import Image, ImageDraw

    src_path = root / "usr/share/mios/portal/icon-512.png"
    if not src_path.is_file():
        raise ValueError(f"missing Portal icon source: {src_path}")
    src = Image.open(src_path).convert("RGBA")
    out: dict[str, bytes] = {}
    for density, legacy_px, fg_px in _ICON_DENSITIES:
        # Standard launcher icon
        legacy = src.resize((legacy_px, legacy_px), Image.Resampling.LANCZOS)
        out[f"mipmap-{density}/ic_launcher.png"] = _render_png_bytes(legacy)

        # Circular launcher icon
        mask = Image.new("L", (legacy_px, legacy_px), 0)
        ImageDraw.Draw(mask).ellipse((0, 0, legacy_px - 1, legacy_px - 1), fill=255)
        rnd = Image.new("RGBA", (legacy_px, legacy_px), (0, 0, 0, 0))
        rnd.paste(legacy, (0, 0), mask)
        out[f"mipmap-{density}/ic_launcher_round.png"] = _render_png_bytes(rnd)

        # Adaptive icon foreground (scaled to Android 72dp safe zone inside 108dp canvas)
        canvas = Image.new("RGBA", (fg_px, fg_px), (0, 0, 0, 0))
        inner_px = max(1, round(fg_px * (72.0 / 108.0)))
        inner = src.resize((inner_px, inner_px), Image.Resampling.LANCZOS)
        offset = (fg_px - inner_px) // 2
        canvas.paste(inner, (offset, offset), inner)
        out[f"mipmap-{density}/ic_launcher_foreground.png"] = _render_png_bytes(canvas)

    xml = _render_adaptive_icon_xml().encode("utf-8")
    out["mipmap-anydpi-v26/ic_launcher.xml"] = xml
    out["mipmap-anydpi-v26/ic_launcher_round.xml"] = xml
    return out


def render_launcher_layout(data: dict[str, Any]) -> bytes:
    """Project desktop status-island defaults and pinned-app order to Android."""
    top = _table(data, "desktop", "topbar")
    visible = _table(top, "visibility")
    pinned = _table(data, "theme", "shell").get("dock_pinned", [])
    lines = ['<?xml version="1.0" encoding="utf-8"?>',
             '<!-- Generated from desktop.topbar and theme.shell.dock_pinned. -->',
             '<resources>']
    for key in ("network", "batteries", "clock", "date", "notifications", "power"):
        lines.append(f'    <bool name="mios_launcher_show_{key}">{str(visible.get(key) is True).lower()}</bool>')
    for key in ("clock_24h", "show_seconds"):
        lines.append(f'    <bool name="mios_launcher_{key}">{str(top.get(key) is True).lower()}</bool>')
    lines.append(f'    <string name="mios_launcher_date_format" translatable="false">{escape(str(top.get("date_format", "ddd d MMM")).replace("ddd", "EEE"))}</string>')
    lines.append('    <string-array name="mios_launcher_desktop_dock" translatable="false">')
    lines.extend(f'        <item>{escape(app)}</item>' for app in pinned if isinstance(app, str))
    lines.extend(('    </string-array>', '</resources>', ''))
    return "\n".join(lines).encode("utf-8")


_PORTAL_ACTION_GLYPHS = (
    "camera", "camera-off", "switch-lens", "mic", "mic-off", "fill", "frame", "settings", "close",
    "back", "forward", "reload", "stop", "menu", "tabs",
)


def render_action_glyphs(root: Path) -> dict[str, bytes]:
    source = root / "usr/share/mios/theme/application-glyphs.json"
    spec = json.loads(source.read_text(encoding="utf-8"))
    box = spec.get("viewBox")
    stroke = spec.get("strokeWidth")
    glyphs = spec.get("glyphs")
    if (spec.get("version") != 1 or not isinstance(box, list) or len(box) != 4 or box[:2] != [0, 0]
            or any(type(x) not in (int, float) or not math.isfinite(x) or x <= 0 for x in box[2:])
            or type(stroke) not in (int, float) or not math.isfinite(stroke) or stroke <= 0
            or not isinstance(glyphs, dict)):
        raise ValueError(f"{source}: unsupported glyph schema")
    width, height = box[2:]
    result: dict[str, bytes] = {}
    for name in _PORTAL_ACTION_GLYPHS:
        paths = glyphs.get(name)
        if not isinstance(paths, list) or not paths or any(
                not isinstance(path, str) or not re.fullmatch(r"[MLHVCAZmlhvcaz0-9.,+ -]+", path) for path in paths):
            raise ValueError(f"{source}: missing or invalid glyph {name}")
        lines = ['<?xml version="1.0" encoding="utf-8"?>',
                 '<!-- Generated from usr/share/mios/theme/application-glyphs.json. -->',
                 '<vector xmlns:android="http://schemas.android.com/apk/res/android"',
                 f'    android:width="{width:g}dp" android:height="{height:g}dp"',
                 f'    android:viewportWidth="{width:g}" android:viewportHeight="{height:g}"'
                 + (' android:autoMirrored="true">' if name in {"back", "forward"} else ">")]
        lines.extend(
            f'    <path android:pathData="{path}" android:fillColor="@android:color/transparent" '
            f'android:strokeColor="@android:color/white" android:strokeWidth="{stroke:g}" '
            'android:strokeLineCap="round" android:strokeLineJoin="round"/>'
            for path in paths
        )
        lines.extend(("</vector>", ""))
        result[f'drawable/portal_glyph_{name.replace("-", "_")}.xml'] = "\n".join(lines).encode("utf-8")
    return result


def render_all(data: dict[str, Any], root: Path | None = None, include_icons: bool = True) -> dict[str, bytes]:
    icon_bg = mios_toml.section(data, "colors").get("bg", "#363450")
    if not isinstance(icon_bg, str) or not _HEX6.fullmatch(icon_bg):
        raise ValueError("missing or invalid [colors].bg for launcher icon background")
    icon_bg = icon_bg.upper()

    files: dict[str, bytes] = {}
    for mode in ("light", "dark"):
        palette = resolve_palette(data, mode)
        glass = resolve_glass(data, mode, palette)
        colors = derive_theme_colors(palette, glass, mode)
        qual = "values" if mode == "light" else "values-night"
        files[f"{qual}/mios_theme_generated.xml"] = _render_colors_xml(colors, mode, icon_bg).encode("utf-8")
        files[f"{qual}/mios_glass_generated.xml"] = _render_glass_xml(glass, mode).encode("utf-8")
    files["values/mios_brand_generated.xml"] = _render_brand_xml(data).encode("utf-8")

    files["values/mios_launcher_layout_generated.xml"] = render_launcher_layout(data)

    if root is not None:
        files.update(render_action_glyphs(root))
        if include_icons:
            files.update(render_icons(root))
    return files


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True, help="Android res directory (e.g. tools/mios-portal-app/app/src/main/res)")
    parser.add_argument("--check", action="store_true", help="Verify generated resources match current SSOT without writing")
    parser.add_argument("--no-icons", action="store_true", help="Skip raster launcher icon generation")
    args = parser.parse_args(argv)
    try:
        data = mios_toml.vendor_tree(str(ROOT))
        files = render_all(data, root=ROOT, include_icons=not args.no_icons)
        for rel, content in sorted(files.items()):
            path = args.out / rel
            if args.check:
                if not path.is_file() or path.read_bytes() != content:
                    raise ValueError(f"{path} differs from current MiOS SSOT")
            else:
                path.parent.mkdir(parents=True, exist_ok=True)
                tmp = path.with_suffix(path.suffix + ".tmp")
                tmp.write_bytes(content)
                tmp.replace(path)
            print(path)
    except (OSError, ValueError) as exc:
        print(f"Android Portal theme export failed: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
