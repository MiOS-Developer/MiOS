#!/usr/bin/env python3
# AI-hint: Generate iOS MiOS Portal SSOT theme, glass physics, brand constants, Asset Catalog colorsets, and AppIcon from mios.toml via the shared Android resolver.
# AI-related: usr/share/mios/mios.toml, tools/render-android-portal-themes.py, tools/mios-portal-ios/, src/mios-rs/mios-tests/src/phones_and_nanokvm/phones.rs
"""Export MiOS SSOT day/night palettes, desktop-matched hyprglass optics, brand strings, Xcode colorsets, and AppIcon for MiOS Portal on iPhone."""

from __future__ import annotations

import argparse
import importlib.util
import io
import json
from pathlib import Path
import sys
from typing import Any

ROOT = Path(__file__).resolve().parents[1]

# Load Android renderer as the single shared SSOT derivation module so iOS and Android cannot drift.
_ANDROID_GEN_PATH = ROOT / "tools/render-android-portal-themes.py"
_spec = importlib.util.spec_from_file_location("mios_android_portal_themes", _ANDROID_GEN_PATH)
if _spec is None or _spec.loader is None:
    raise RuntimeError(f"Unable to load shared SSOT resolver from {_ANDROID_GEN_PATH}")
_android = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_android)

mios_toml = _android.mios_toml
glass_frost = _android.glass_frost
resolve_palette = _android.resolve_palette
resolve_glass = _android.resolve_glass
derive_theme_colors = _android.derive_theme_colors
_HEX6 = _android._HEX6
_table = _android._table

# Default placeholder stays generic (matching commit 73604e0fd and Android strings.xml);
# the operator tailnet URL is exposed strictly as an opt-in user-selectable preset in Settings.
DEFAULT_PORTAL_URL = "https://mios.your-tailnet.ts.net/"
TAILNET_PRESET_PORTAL_URL = "https://portal.taildd86d0.ts.net/"

_SWIFT_COLOR_KEYS: tuple[tuple[str, str], ...] = (
    ("pageBg", "mios_page_bg"),
    ("systemBarBg", "mios_system_bar_bg"),
    ("surfaceTint", "mios_surface_tint"),
    ("surfaceSolid", "mios_surface_solid"),
    ("surfaceRaised", "mios_surface_raised"),
    ("textPrimary", "mios_text_primary"),
    ("textSecondary", "mios_text_secondary"),
    ("link", "mios_link"),
    ("accent", "mios_accent"),
    ("panel", "mios_panel"),
    ("primaryBg", "mios_primary_bg"),
    ("primaryFg", "mios_primary_fg"),
    ("ok", "mios_ok"),
    ("warn", "mios_warn"),
    ("error", "mios_error"),
    ("info", "mios_info"),
    ("subtle", "mios_subtle"),
    ("silver", "mios_silver"),
    ("glassFill", "mios_glass_fill"),
    ("glassTint", "mios_glass_tint"),
    ("glassOutline", "mios_glass_outline"),
    ("glassHover", "mios_glass_hover"),
    ("glassActive", "mios_glass_active"),
    ("glassScrim", "mios_glass_scrim"),
    ("glassSpecular", "mios_glass_specular"),
    ("glassBevelLight", "mios_glass_bevel_light"),
    ("glassBevelShadow", "mios_glass_bevel_shadow"),
    ("glassFresnel", "mios_glass_fresnel"),
    ("glassChromaTop", "mios_glass_chroma_top"),
    ("glassChromaBottom", "mios_glass_chroma_bottom"),
    ("glassElevationShadow", "mios_glass_elevation_shadow"),
    ("backdropGlowAccent", "mios_backdrop_glow_accent"),
    ("backdropGlowPanel", "mios_backdrop_glow_panel"),
    ("backdropGlowOk", "mios_backdrop_glow_ok"),
    ("backdropGlowWarm", "mios_backdrop_glow_warm"),
    ("agentGlow0", "mios_agent_glow_0"),
    ("agentGlow1", "mios_agent_glow_1"),
    ("agentGlow2", "mios_agent_glow_2"),
)


def _parse_argb_hex(hex_str: str) -> tuple[int, int, int, int]:
    h = hex_str.lstrip("#").upper()
    if len(h) == 6:
        return 0xFF, int(h[0:2], 16), int(h[2:4], 16), int(h[4:6], 16)
    if len(h) == 8:
        return int(h[0:2], 16), int(h[2:4], 16), int(h[4:6], 16), int(h[6:8], 16)
    raise ValueError(f"invalid hex color: {hex_str!r}")


def _fmt_float(value: float) -> str:
    s = f"{float(value):.4f}".rstrip("0").rstrip(".")
    if not s or s == "-0":
        return "0.0"
    if "." not in s:
        return s + ".0"
    return s


def _swift_string(value: str) -> str:
    escaped = (
        value.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\r", "\\r")
    )
    return f'"{escaped}"'


def _swift_rgba(hex_str: str) -> str:
    a, r, g, b = _parse_argb_hex(hex_str)
    argb = (a << 24) | (r << 16) | (g << 8) | b
    return f"MiOSColorRGBA(argb: 0x{argb:08X})"


def _colorset_component(byte_val: int) -> str:
    return f"{byte_val / 255.0:.6f}"


def _colorset_json(light_hex: str, dark_hex: str) -> bytes:
    la, lr, lg, lb = _parse_argb_hex(light_hex)
    da, dr, dg, db = _parse_argb_hex(dark_hex)
    payload = {
        "colors": [
            {
                "color": {
                    "color-space": "srgb",
                    "components": {
                        "alpha": _colorset_component(la),
                        "blue": _colorset_component(lb),
                        "green": _colorset_component(lg),
                        "red": _colorset_component(lr),
                    },
                },
                "idiom": "universal",
            },
            {
                "appearances": [
                    {"appearance": "luminosity", "value": "dark"},
                ],
                "color": {
                    "color-space": "srgb",
                    "components": {
                        "alpha": _colorset_component(da),
                        "blue": _colorset_component(db),
                        "green": _colorset_component(dg),
                        "red": _colorset_component(dr),
                    },
                },
                "idiom": "universal",
            },
        ],
        "info": {"author": "mios-ssot", "version": 1},
    }
    return (json.dumps(payload, indent=2, sort_keys=True) + "\n").encode("utf-8")


def _asset_name(android_key: str) -> str:
    parts = android_key.split("_")
    return parts[0] + "".join(p.capitalize() for p in parts[1:])


def _render_swift_tokens(
    data: dict[str, Any],
    light_colors: dict[str, str],
    dark_colors: dict[str, str],
    light_glass: dict[str, Any],
    dark_glass: dict[str, Any],
    icon_bg: str,
) -> bytes:
    gecko = _table(data, "desktop", "portal", "gecko")
    name = gecko.get("name")
    short_name = gecko.get("short_name")
    if not isinstance(name, str) or not name.strip() or not name.isprintable():
        raise ValueError("missing or invalid [desktop.portal.gecko].name")
    if not isinstance(short_name, str) or not short_name.strip() or not short_name.isprintable():
        raise ValueError("missing or invalid [desktop.portal.gecko].short_name")

    def emit_palette(label: str, colors: dict[str, str]) -> list[str]:
        lines = [f"    public static let {label} = MiOSThemePaletteGenerated("]
        for swift_key, xml_key in _SWIFT_COLOR_KEYS:
            lines.append(f"        {swift_key}: {_swift_rgba(colors[xml_key])},")
        lines.append(f"        iconBg: {_swift_rgba(icon_bg)}")
        lines.append("    )")
        return lines

    def emit_optics(label: str, g: dict[str, Any], is_dark: bool) -> list[str]:
        return [
            f"    public static let {label} = MiOSGlassOpticsGenerated(",
            f"        isDarkTheme: {'true' if is_dark else 'false'},",
            f"        edgePass: {_fmt_float(g['edge_pass'])},",
            f"        edgePassWidthPt: {_fmt_float(g['edge_width'])},",
            f"        bevelSizePt: {_fmt_float(g['bevel_size'])},",
            f"        bevelAngleDeg: {_fmt_float(g['bevel_angle'])},",
            f"        specularAngleDeg: {_fmt_float(g['specular_angle'])},",
            f"        chromaticAberration: {_fmt_float(g['chromatic_aberration'])},",
            f"        refractionStrength: {_fmt_float(g['refraction_strength'])},",
            f"        refractionFlow: {_fmt_float(g['refraction_flow'])},",
            f"        refractionSpread: {_fmt_float(g['refraction_spread'])},",
            f"        lensDistortion: {_fmt_float(g['lens_distortion'])},",
            f"        edgeThickness: {_fmt_float(g['edge_thickness'])},",
            f"        bevelStrength: {_fmt_float(g['bevel_strength'])},",
            f"        bevelShadow: {_fmt_float(g['bevel_shadow'])},",
            f"        fresnelStrength: {_fmt_float(g['fresnel_strength'])},",
            f"        specularStrength: {_fmt_float(g['specular_strength'])},",
            f"        glassOpacity: {_fmt_float(g['glass_opacity'])},",
            f"        blurNoise: {_fmt_float(g['blur_noise'])},",
            f"        blurVibrancy: {_fmt_float(g['blur_vibrancy'])},",
            f"        blurVibrancyDarkness: {_fmt_float(g['blur_vibrancy_darkness'])},",
            f"        blurContrast: {_fmt_float(g['blur_contrast'])},",
            f"        blurBrightness: {_fmt_float(g['blur_brightness'])},",
            f"        inactiveOpacity: {_fmt_float(g['inactive_opacity'])},",
            f"        dimStrength: {_fmt_float(g['dim_strength'])},",
            f"        frostSigmaPt: {_fmt_float(g['frost'])},",
            f"        saturation: {_fmt_float(g['saturation'])},",
            f"        brightness: {_fmt_float(g['brightness'])},",
            f"        contrast: {_fmt_float(g['contrast'])},",
            f"        adaptiveDim: {_fmt_float(g['adaptive_dim'])},",
            f"        tintAlpha: {_fmt_float(g['tint_alpha'])},",
            f"        fillPct: {int(g['fill_pct'])},",
            f"        outlinePct: {int(g['outline_pct'])}",
            "    )",
        ]

    g = light_glass
    lines: list[str] = [
        "// Generated by tools/render-ios-portal-themes.py from usr/share/mios/mios.toml. Do not edit by hand.",
        "import Foundation",
        "",
        "public struct MiOSColorRGBA: Equatable, Sendable {",
        "    public let argb: UInt32",
        "",
        "    public init(argb: UInt32) {",
        "        self.argb = argb",
        "    }",
        "",
        "    public var alpha: Double { Double((argb >> 24) & 0xFF) / 255.0 }",
        "    public var red: Double { Double((argb >> 16) & 0xFF) / 255.0 }",
        "    public var green: Double { Double((argb >> 8) & 0xFF) / 255.0 }",
        "    public var blue: Double { Double(argb & 0xFF) / 255.0 }",
        "",
        "    public var hexString: String {",
        "        let a = (argb >> 24) & 0xFF",
        "        if a == 0xFF {",
        '            return String(format: "#%06X", argb & 0x00FF_FFFF)',
        "        }",
        '        return String(format: "#%08X", argb)',
        "    }",
        "}",
        "",
        "public enum MiOSBrandGenerated {",
        f"    public static let appName = {_swift_string(name.strip())}",
        f"    public static let appShortName = {_swift_string(short_name.strip())}",
        f"    public static let defaultPortalURL = {_swift_string(DEFAULT_PORTAL_URL)}",
        "    public static let portalPresetURLs: [String] = [",
        f"        {_swift_string(DEFAULT_PORTAL_URL)},",
        f"        {_swift_string(TAILNET_PRESET_PORTAL_URL)}",
        "    ]",
        "}",
        "",
        "public struct MiOSThemePaletteGenerated: Equatable, Sendable {",
    ]
    for swift_key, _ in _SWIFT_COLOR_KEYS:
        lines.append(f"    public let {swift_key}: MiOSColorRGBA")
    lines.append("    public let iconBg: MiOSColorRGBA")
    lines.append("")
    lines.extend(emit_palette("light", light_colors))
    lines.append("")
    lines.extend(emit_palette("dark", dark_colors))
    lines.extend([
        "}",
        "",
        "public struct MiOSGlassOpticsGenerated: Equatable, Sendable {",
        "    public let isDarkTheme: Bool",
        "    public let edgePass: Double",
        "    public let edgePassWidthPt: Double",
        "    public let bevelSizePt: Double",
        "    public let bevelAngleDeg: Double",
        "    public let specularAngleDeg: Double",
        "    public let chromaticAberration: Double",
        "    public let refractionStrength: Double",
        "    public let refractionFlow: Double",
        "    public let refractionSpread: Double",
        "    public let lensDistortion: Double",
        "    public let edgeThickness: Double",
        "    public let bevelStrength: Double",
        "    public let bevelShadow: Double",
        "    public let fresnelStrength: Double",
        "    public let specularStrength: Double",
        "    public let glassOpacity: Double",
        "    public let blurNoise: Double",
        "    public let blurVibrancy: Double",
        "    public let blurVibrancyDarkness: Double",
        "    public let blurContrast: Double",
        "    public let blurBrightness: Double",
        "    public let inactiveOpacity: Double",
        "    public let dimStrength: Double",
        "    public let frostSigmaPt: Double",
        "    public let saturation: Double",
        "    public let brightness: Double",
        "    public let contrast: Double",
        "    public let adaptiveDim: Double",
        "    public let tintAlpha: Double",
        "    public let fillPct: Int",
        "    public let outlinePct: Int",
        "",
    ])
    lines.extend(emit_optics("light", light_glass, is_dark=False))
    lines.append("")
    lines.extend(emit_optics("dark", dark_glass, is_dark=True))
    lines.extend([
        "}",
        "",
        "public enum MiOSLayoutTokensGenerated {",
        f"    public static let cornerRadiusPt: Double = {_fmt_float(g['radius_px'])}",
        f"    public static let cornerRadiusSmPt: Double = {_fmt_float(max(0, g['radius_px'] - g['inset_px']))}",
        f"    public static let portalRadiusPt: Double = {_fmt_float(g['portal_radius_px'])}",
        f"    public static let cornerPower: Double = {_fmt_float(g['corner_power'])}",
        f"    public static let insetPt: Double = {_fmt_float(g['inset_px'])}",
        f"    public static let edgeMarginPt: Double = {_fmt_float(g['edge_margin_px'])}",
        f"    public static let focusWidthPt: Double = {_fmt_float(g['focus_px'])}",
        f"    public static let touchTargetPt: Double = {_fmt_float(g['touch_px'])}",
        f"    public static let fieldHeightPt: Double = {_fmt_float(g['field_px'])}",
        f"    public static let controlHeightPt: Double = {_fmt_float(g['control_px'])}",
        f"    public static let rowHeightPt: Double = {_fmt_float(g['row_px'])}",
        f"    public static let compactHeightPt: Double = {_fmt_float(g['compact_px'])}",
        f"    public static let heroSizePt: Double = {_fmt_float(g['hero_px'])}",
        f"    public static let shadowYPt: Double = {_fmt_float(g['shadow_y_px'])}",
        f"    public static let shadowBlurPt: Double = {_fmt_float(g['shadow_blur_px'])}",
        f"    public static let gapPt: Double = {_fmt_float(g['gap_px'])}",
        f"    public static let dockHeightPt: Double = {_fmt_float(g['dock_height_px'])}",
        f"    public static let topHeightPt: Double = {_fmt_float(g['top_height_px'])}",
        f"    public static let topWidthPt: Double = {_fmt_float(g['top_width_px'])}",
        f"    public static let appIconSizePt: Double = {_fmt_float(g['app_icon_px'])}",
        f"    public static let appTileSizePt: Double = {_fmt_float(g['app_tile_px'])}",
        f"    public static let drawerPaneMarginPt: Double = {_fmt_float(g['drawer_pane_margin_px'])}",
        f"    public static let panelPinnedGapPt: Double = {_fmt_float(g['panel_pinned_gap_px'])}",
        f"    public static let panelMinHeightPt: Double = {_fmt_float(g['panel_min_height_px'])}",
        f"    public static let agentGlowBloomPt: Double = {_fmt_float(g['agent_glow_bloom_px'])}",
        f"    public static let agentGlowEnabled: Bool = {'true' if g['agent_glow_enabled'] else 'false'}",
        f"    public static let agentGlowPausedAlphaPct: Int = {int(g['agent_glow_paused_alpha_pct'])}",
        f"    public static let motionMs: Int = {int(g['motion_ms'])}",
        f"    public static let panelTransitionMs: Int = {int(g['panel_transition_ms'])}",
        f"    public static let backdropFadePct: Int = {int(g['backdrop_fade_pct'])}",
        f"    public static let drawerFillPct: Int = {int(g['drawer_fill_pct'])}",
        f"    public static let shellScrimPct: Int = {int(g['shell_scrim_pct'])}",
        f"    public static let fsXsPt: Double = {_fmt_float(g['fs_xs'])}",
        f"    public static let fsSmPt: Double = {_fmt_float(g['fs_sm'])}",
        f"    public static let fsMdPt: Double = {_fmt_float(g['fs_md'])}",
        f"    public static let fsBasePt: Double = {_fmt_float(g['fs_base'])}",
        f"    public static let fsLgPt: Double = {_fmt_float(g['fs_lg'])}",
        f"    public static let fsBrandPt: Double = {_fmt_float(g['fs_brand'])}",
        f"    public static let fsH1Pt: Double = {_fmt_float(g['fs_h1'])}",
        "}",
        "",
    ])
    return "\n".join(lines).encode("utf-8")


def render_app_icon(root: Path, icon_bg: str) -> dict[str, bytes]:
    from PIL import Image

    src_path = root / "usr/share/mios/portal/icon-512.png"
    if not src_path.is_file():
        raise ValueError(f"missing Portal icon source: {src_path}")
    _, r, g, b = _parse_argb_hex(icon_bg)
    src = Image.open(src_path).convert("RGBA")
    # Apple rejects App Store icons containing an alpha channel; composite onto SSOT [colors].bg.
    canvas = Image.new("RGB", (1024, 1024), (r, g, b))
    inner_px = 768
    inner = src.resize((inner_px, inner_px), Image.Resampling.LANCZOS)
    offset = (1024 - inner_px) // 2
    canvas.paste(inner, (offset, offset), inner)
    buf = io.BytesIO()
    canvas.save(buf, format="PNG", optimize=False, compress_level=9)
    contents = {
        "images": [
            {
                "filename": "AppIcon-1024.png",
                "idiom": "universal",
                "platform": "ios",
                "size": "1024x1024",
            }
        ],
        "info": {"author": "mios-ssot", "version": 1},
    }
    return {
        "Resources/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png": buf.getvalue(),
        "Resources/Assets.xcassets/AppIcon.appiconset/Contents.json": (
            json.dumps(contents, indent=2, sort_keys=True) + "\n"
        ).encode("utf-8"),
    }


def render_all(data: dict[str, Any], root: Path | None = None, include_icons: bool = True) -> dict[str, bytes]:
    icon_bg = mios_toml.section(data, "colors").get("bg", "")
    if not isinstance(icon_bg, str) or not _HEX6.fullmatch(icon_bg):
        raise ValueError("missing or invalid [colors].bg for AppIcon background")
    icon_bg = icon_bg.upper()

    light_pal = resolve_palette(data, "light")
    dark_pal = resolve_palette(data, "dark")
    light_glass = resolve_glass(data, "light", light_pal)
    dark_glass = resolve_glass(data, "dark", dark_pal)
    light_colors = derive_theme_colors(light_pal, light_glass, "light")
    dark_colors = derive_theme_colors(dark_pal, dark_glass, "dark")

    files: dict[str, bytes] = {
        "Sources/MiOSPortalCore/Generated/MiOSThemeTokensGenerated.swift": _render_swift_tokens(
            data, light_colors, dark_colors, light_glass, dark_glass, icon_bg
        ),
        "Resources/Assets.xcassets/Contents.json": (
            json.dumps({"info": {"author": "mios-ssot", "version": 1}}, indent=2, sort_keys=True) + "\n"
        ).encode("utf-8"),
    }

    for _, xml_key in _SWIFT_COLOR_KEYS:
        name = _asset_name(xml_key)
        files[f"Resources/Assets.xcassets/{name}.colorset/Contents.json"] = _colorset_json(
            light_colors[xml_key], dark_colors[xml_key]
        )
    files["Resources/Assets.xcassets/miosIconBg.colorset/Contents.json"] = _colorset_json(icon_bg, icon_bg)

    if include_icons and root is not None:
        files.update(render_app_icon(root, icon_bg))
    return files


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--out",
        type=Path,
        required=True,
        help="iOS project root directory (e.g. tools/mios-portal-ios)",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify generated Swift tokens and Asset Catalog match current SSOT without writing",
    )
    parser.add_argument("--no-icons", action="store_true", help="Skip 1024x1024 AppIcon PNG generation")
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
        print(f"iOS Portal theme export failed: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
