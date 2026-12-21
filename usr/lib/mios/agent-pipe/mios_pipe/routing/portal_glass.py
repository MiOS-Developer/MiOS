# AI-hint: The Portal's one glass and style for every page agent-pipe draws: style_tokens(merged) resolves [theme.portal_style] (every key of the vendor table -- the installed mios.toml's, each key it lacks filled from the build's snapshot of the same SSOT table that bundle.ts writes into home.js as MIOS_VENDOR_STYLE (vendor_snapshot), so a host whose mios.toml is older than its Portal is never unstyled; style_health names the missing keys and the file, logged once and shown as an Overview notice -- an overlay value only when it has the vendor's type and its unit's range, else the vendor's), glass_css(merged) is the CSS of the home shell's shared part (usr/lib/mios/ts/portal/styles.ts glassCss, ported line for line and held identical by test_mios_portal_home.py): the [theme.shell] corner/padding/fill/outline, every style token as a --mh-* custom property, the dark and light roles from [colors], the surfaces (--mh-glass, --mh-solid, --mh-hover, --mh-line, --mh-dim, --mh-elevation), the desktop's hyprglass glass in both themes (--mh-g-filter/-tint/-spec/-edge) and the .mios-glass class. GET /portal/glass.css serves it with the [colors] projection, without a sign-in (no secret in it), ETag-revalidated, so any page (the sign-in, terminal and desktop pages, the NanoKVM AI Mode overlay) can link it.
# AI-related: /usr/lib/mios/ts/portal/styles.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py (glass_tokens, boot_payload), /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py (_portal_theme_css), /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_app.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py, /usr/lib/mios/agent-pipe/test_mios_portal_home.py, /usr/share/mios/mios.toml [theme.portal_style] [theme.shell] [desktop.hyprland.hyprglass]
# AI-functions: js_num, style_var, style_vars, vendor_snapshot, style_health, style_tokens, glass_look, glass_css_of, glass_css, roles_css, glass_head, theme_attr, portal_glass_css

from __future__ import annotations

import hashlib
import json
import logging
import math
import re
from typing import Any, Optional

from fastapi import APIRouter, Request
from fastapi.responses import Response

Json = dict[str, Any]

# A key's unit suffix: (suffix, CSS unit, the largest value it may take); no suffix: a plain number up to 16 (styles.ts STYLE_UNITS).
_UNITS = (("_px", "px", 4096), ("_rem", "rem", 256), ("_pct", "%", 100), ("_vw", "vw", 100), ("_dvh", "dvh", 100),
          ("_ch", "ch", 256), ("_ms", "ms", 10000))
_KEY = re.compile(r"[a-z][a-z0-9_]{0,40}")
_TEXT = re.compile(r"[A-Za-z0-9 ,.'\"%()+\-/]{1,160}")
_MAX_LIST = 32


def js_num(n: float) -> str:
    """A number as JavaScript prints it in a template (`${n}`): 2 not 2.0, 0 not -0."""
    n = float(n)
    if n == 0:
        return "0"
    return str(int(n)) if n.is_integer() and abs(n) < 1e21 else repr(n)


def _round(x: float) -> float:
    """JavaScript's Math.round."""
    return float(math.floor(x + 0.5))


def _is_num(v: Any) -> bool:
    return isinstance(v, (int, float)) and not isinstance(v, bool) and math.isfinite(v)


def _unit(key: str) -> tuple[str, str, float]:
    return next(((s, u, h) for s, u, h in _UNITS if key.endswith(s)), ("", "", 16))


def style_var(key: str, value: Any) -> Optional[tuple[str, str]]:
    """One token as (custom property, value), or None for a key or value the page does not take (styles.ts styleVar)."""
    if not isinstance(key, str) or not _KEY.fullmatch(key) or isinstance(value, list):
        return None
    suffix, unit, high = _unit(key)
    name = "--mh-" + key[:len(key) - len(suffix)].replace("_", "-")
    if isinstance(value, str):
        return (name, value) if not suffix and _TEXT.fullmatch(value) else None
    return (name, js_num(value) + unit) if _is_num(value) and 0 <= value <= high else None


def _items(key: str, value: Any) -> list[tuple[str, Any]]:
    if not isinstance(value, list):
        return [(key, value)]
    suffix = _unit(key)[0]
    stem = key[:len(key) - len(suffix)]
    return [(f"{stem}_{i + 1}{suffix}", v) for i, v in enumerate(value)]


def style_vars(style: Optional[Json]) -> str:
    """Every token as custom-property declarations, in the table's order (styles.ts styleVars)."""
    out = ""
    for key, value in (style or {}).items():
        for k, v in _items(key, value):
            kv = style_var(k, v)
            if kv:
                out += kv[0] + ":" + kv[1] + ";"
    return out


def _valid(key: str, value: Any, like: Any) -> bool:
    if isinstance(like, list):
        return (isinstance(value, list) and 0 < len(value) <= _MAX_LIST
                and all(style_var(k, v) is not None for k, v in _items(key, value)))
    return type(value) is type(like) or (_is_num(value) and _is_num(like)) if style_var(key, value) else False


def _table(data: Any, *path: str) -> Json:
    for p in path:
        data = data.get(p) if isinstance(data, dict) else None
    return data if isinstance(data, dict) else {}


_VENDOR: list[Json] = []
_HEALTH: list[Optional[Json]] = []
_PRELUDE = "const MIOS_VENDOR_STYLE = "


def vendor_snapshot(bundle: Optional[str] = None) -> Json:
    """The vendor [theme.portal_style] table as of the bundle build (home.js MIOS_VENDOR_STYLE, written by bundle.ts
    from usr/share/mios/mios.toml); {} when the bundle or the line is missing or unreadable."""
    if bundle is None:
        from mios_pipe.routing import portal_home
        bundle = portal_home.BUNDLE
    try:
        with open(bundle, encoding="utf-8") as fh:
            for _n, line in zip(range(8), fh):
                if line.startswith(_PRELUDE) and line.rstrip().endswith(";"):
                    data = json.loads(line[len(_PRELUDE):].rstrip()[:-1])
                    return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        logging.getLogger("mios-agent-pipe").warning("portal: no build-time style snapshot in %s", bundle, exc_info=True)
    return {}


def _fill(live: Json, snapshot: Json) -> tuple[Json, list[str]]:
    """The live vendor table with every key it lacks (or holds in a form the page cannot take) filled from the snapshot,
    in the snapshot's order, then the live table's own extra keys; and the names of the keys filled."""
    ok = {k: v for k, v in live.items() if _valid(k, v, v)}
    out = {k: ok.get(k, v) for k, v in snapshot.items()}
    out.update((k, v) for k, v in ok.items() if k not in out)
    return out, [k for k in snapshot if k not in ok]


def _vendor_style() -> Json:
    if not _VENDOR:
        import mios_toml
        try:
            live = _table(mios_toml.load_vendor(), "theme", "portal_style")
        except Exception:  # noqa: BLE001 -- no vendor file: the snapshot alone, never a crash
            live = {}
        out, missing = _fill(live, vendor_snapshot())
        health = None
        if missing:
            try:
                path = mios_toml._tier_dirs()[0]
            except Exception:  # noqa: BLE001
                path = "/usr/share/mios/mios.toml"
            health = {"file": path, "missing": missing}
            logging.getLogger("mios-agent-pipe").warning(
                "portal: %s lacks [theme.portal_style] keys %s (older than this Portal); using the build-time values",
                path, ", ".join(missing))
        _HEALTH[:] = [health]
        _VENDOR.append(out)
    return _VENDOR[0]


def style_health() -> Optional[Json]:
    """{file, missing} when the installed vendor mios.toml lacks [theme.portal_style] keys the Portal was built with
    (they are filled from the snapshot), else None."""
    _vendor_style()
    return _HEALTH[0] if _HEALTH else None


def style_tokens(merged: Json, vendor: Optional[Json] = None) -> Json:
    """[theme.portal_style] for the pages: every key of the vendor table, in its order; the layered value when it has the
    vendor's type and its unit's range (a list: every item), else the vendor's. A key the vendor does not have is ignored."""
    base = _table(vendor, "theme", "portal_style") if vendor is not None else _vendor_style()
    given = _table(merged, "theme", "portal_style")
    out: Json = {}
    for key, like in base.items():
        if not _valid(key, like, like):
            continue
        value = given.get(key, like)
        out[key] = value if _valid(key, value, like) else like
    return out


def _bounded(n: Any, low: float, high: float, fallback: int) -> int:
    return int(_round(n)) if _is_num(n) and low <= n <= high else fallback


def _real(n: Any, low: float, high: float, fallback: float) -> float:
    return _round(n * 1e4) / 1e4 if _is_num(n) and low <= n <= high else fallback


def _pigment(p: Optional[Json], gain: float, fallback: str) -> str:
    raw = p.get("name") if isinstance(p, dict) else None
    name = raw.replace("_", "-") if isinstance(raw, str) and re.fullmatch(r"[a-z][a-z0-9_]{0,40}", raw) else fallback
    pct = _round(min(1.0, _real(p.get("alpha") if isinstance(p, dict) else None, 0, 16, 1) * gain) * 1e4) / 100
    colour = f"var(--{name})" if name == fallback else f"var(--{name},var(--{fallback}))"
    return f"color-mix(in srgb,{colour} {js_num(pct)}%,transparent)"


def glass_look(look: Json, edge_pass: Any, edge_width: Any) -> str:
    """One glass theme's custom properties (styles.ts glassLook): frost, tint, specular streak, bevel ring and rim."""
    gain = 1 + _real(edge_pass, 0, 4, 0)
    frost = _real(look.get("frost"), 0, 256, 0)
    size = _real(look.get("bevel_size"), 0, 64, 0)
    width = _real(edge_width, 0, 256, 0) or size
    spec = (_real(look.get("specular_angle"), 0, 360, 0) + 180) % 360
    # Give the rim a radial lobe whose center follows the same lighting angle as the desktop.
    angle = spec * math.pi / 180
    light_x, light_y = math.sin(angle), math.cos(angle)
    rim_x, rim_y = _round(50 - 50 * light_x), _round(50 + 50 * light_y)
    rim_depth = js_num(_round(width * 3 * 1e3) / 1e3)
    rim_axes = f"66% {rim_depth}px" if abs(light_y) >= abs(light_x) else f"{rim_depth}px 66%"
    turn = _real(look.get("bevel_angle"), 0, 360, 0) * math.pi / 180

    def off(v: float) -> float:
        return _round(v * (size / 4) * 1e3) / 1e3 + 0

    dx, dy, soft = off(-math.sin(turn)), off(math.cos(turn)), _round((size / 2) * 1e3) / 1e3
    bevel, fresnel = look.get("bevel") or {}, look.get("fresnel") or {}
    lit = _pigment({"name": bevel.get("name"), "alpha": _real(bevel.get("alpha"), 0, 1, 1) * _real(look.get("bevel_strength"), 0, 4, 0)}, gain, "fg")
    shade = _pigment({"name": "bg", "alpha": _real(look.get("bevel_shadow"), 0, 4, 0)}, gain, "bg")
    rim = _pigment({"name": fresnel.get("name"), "alpha": _real(fresnel.get("alpha"), 0, 1, 1) * _real(look.get("fresnel_strength"), 0, 4, 0)}, gain, "subtle")
    streak = _pigment({"name": bevel.get("name"), "alpha": _real(look.get("specular_strength"), 0, 4, 0)}, gain, "fg")
    j = js_num
    return (f"--mh-g-filter:blur(calc({j(frost)} * var(--mh-device-px,1px))) saturate({j(_real(look.get('saturation'), 0, 4, 1))}) "
            f"brightness({j(_real(look.get('brightness'), 0, 4, 1))}) contrast({j(_real(look.get('contrast'), 0, 4, 1))});"
            f"--mh-g-tint:{_pigment(look.get('tint'), 1, 'bg')};"
            f"--mh-g-spec:linear-gradient({j(spec)}deg,{streak},transparent {j(width)}px),"
            f"radial-gradient(ellipse {rim_axes} at {j(rim_x)}% {j(rim_y)}%,{rim},transparent);"
            f"--mh-g-edge:inset {j(dx)}px {j(dy)}px {j(soft)}px {lit},inset {j(-dx + 0)}px {j(-dy + 0)}px {j(soft)}px {shade},"
            f"inset 0 0 {j(width)}px {rim}")


# styles.ts ACCESS_CSS, character for character: the person's reduced-transparency (solid surfaces, no frost),
# forced-colors (system colours, outlines) and reduced-motion settings, after the glass on every Portal page.
ACCESS_CSS = (
    "@media (prefers-reduced-transparency:reduce){:root{--mh-glass:var(--mh-solid);--mh-fill-tint:var(--mh-solid);--mh-raised:var(--mh-solid);--mh-backdrop:var(--c-page);--mh-g-edge:0 0 transparent}\n"
    "*,::before,::after{-webkit-backdrop-filter:none!important;backdrop-filter:none!important}}\n"
    "@media (forced-colors:active){:root{--mh-glass:Canvas;--mh-solid:Canvas;--mh-line:CanvasText;--mh-hover:Canvas;--mh-raised:Canvas;--mh-backdrop:Canvas}\n"
    "*,::before,::after{-webkit-backdrop-filter:none!important;backdrop-filter:none!important;box-shadow:none!important}\n"
    ".mios-glass{border-color:CanvasText}:focus-visible{outline-color:Highlight}}\n"
    "@media (prefers-reduced-motion:reduce){*,::before,::after{animation:none!important;transition:none!important;scroll-behavior:auto!important}}\n")


def glass_css_of(glass: Optional[Json], style: Optional[Json]) -> str:
    """styles.ts glassCss(glass, style), character for character."""
    g = glass or {}
    s = style or {}
    rad_in = g.get("radius")
    if rad_in is None and s:
        rad_in = s.get("radius_px") if s.get("radius_px") is not None else s.get("rad_px")
    inset_in = g.get("inset")
    if inset_in is None and s:
        inset_in = s.get("inset_px")
    fill_in = g.get("fill")
    if fill_in is None and s:
        fill_in = s.get("fill_opacity_pct", s.get("fill_pct"))
    line_in = g.get("outline")
    if line_in is None and s:
        line_in = s.get("outline_opacity_pct", s.get("outline_pct"))
    rad, inset = _bounded(rad_in, 0, 4096, 20), _bounded(inset_in, 0, 24, 6)
    fill, line = _bounded(fill_in, 0, 100, 22), _bounded(line_in, 0, 100, 14)
    page = _bounded(g.get("page"), 0, 100, 62)
    dock, margin = _bounded(g.get("dock_height"), 0, 128, 56), _bounded(g.get("edge_margin"), 0, 64, 8)
    # CSS's superellipse parameter is log2(p), not the desktop exponent p itself.
    corner = js_num(_round(math.log2(_real(g.get("corner_power"), 2, 10, 2)) * 1e4) / 1e4)
    dark = g.get("dark")
    light = g.get("light") or dark
    desk = ""
    if dark and light:
        desk = (f":root{{{glass_look(dark, g.get('edge_pass'), g.get('edge_width'))};\n"
                "--mh-glass:var(--mh-g-spec),linear-gradient(var(--mh-g-tint),var(--mh-g-tint)),var(--mh-fill-tint)}\n"
                f":root[data-theme=light]{{{glass_look(light, g.get('edge_pass'), g.get('edge_width'))}}}\n"
                ".mios-glass{box-shadow:var(--mh-g-edge),var(--mh-elevation)}\n"
                "@supports ((backdrop-filter:blur(1px)) or (-webkit-backdrop-filter:blur(1px))){.mios-glass{-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}}\n")
    return (
        "\n"
        f":root{{color-scheme:dark;{style_vars(style)}--mh-rad:{rad}px;--mh-inset:{inset}px;--mh-fill:{fill}%;--mh-outline:{line}%;--mh-page-alpha:{page}%;\n"
        f"--mh-dock-height:{dock}px;--mh-edge-margin:{margin}px;--mh-corner-k:{corner};--mh-radius:var(--mh-rad);--mh-rad-in:max(0px,calc(var(--mh-rad) - var(--mh-inset)));\n"
        "--c-page:var(--bg);--c-text:var(--fg);--c-tint:var(--panel);--c-link:color-mix(in srgb,var(--accent) var(--mh-link-mix),var(--fg));\n"
        "--c-ok:var(--ok2,var(--ok));--c-bad:color-mix(in srgb,var(--bad) var(--mh-bad-mix),var(--fg));--c-warn:color-mix(in srgb,var(--warn) var(--mh-warn-mix),var(--fg));\n"
        "--c-glow:color-mix(in srgb,var(--accent) var(--mh-glow-mix),transparent);--c-shade:color-mix(in srgb,var(--bg) var(--mh-shade-mix),transparent)}\n"
        ":root[data-theme=light]{color-scheme:light;--c-page:var(--fg);--c-text:var(--bg);--c-tint:var(--c-page);--c-link:var(--panel);\n"
        "--c-ok:color-mix(in srgb,var(--ok) var(--mh-light-ok-mix),var(--bg));--c-bad:color-mix(in srgb,var(--bad) var(--mh-light-bad-mix),var(--bg));--c-warn:color-mix(in srgb,var(--warn) var(--mh-light-warn-mix),var(--bg));\n"
        "--c-glow:color-mix(in srgb,var(--info) var(--mh-light-glow-mix),transparent);--c-shade:color-mix(in srgb,var(--bg) var(--mh-light-shade-mix),transparent)}\n"
        "@supports (color:oklch(from currentColor l c h)){:root[data-theme=light]{--c-page:oklch(from var(--fg) var(--mh-light-page) calc(c * var(--mh-light-page-chroma)) h);--c-tint:oklch(from var(--fg) var(--mh-light-tint) calc(c * var(--mh-light-tint-chroma)) h)}}\n"
        ":root{--mh-fill-tint:color-mix(in srgb,var(--c-tint) var(--mh-fill),transparent);--mh-glass:var(--mh-fill-tint);\n"
        "--mh-solid:color-mix(in srgb,var(--c-tint) var(--mh-solid-mix),var(--c-page));--mh-page-tint:color-mix(in srgb,var(--c-page) var(--mh-page-alpha),transparent);--mh-raised:linear-gradient(var(--mh-page-tint),var(--mh-page-tint)),var(--mh-glass);--mh-backdrop:radial-gradient(var(--mh-backdrop-glows-1),var(--c-glow),transparent var(--mh-backdrop-fade)),radial-gradient(var(--mh-backdrop-glows-2),color-mix(in srgb,var(--panel) var(--mh-backdrop-panel-mix),transparent),transparent var(--mh-backdrop-fade)),radial-gradient(ellipse at right var(--mh-backdrop-fade),color-mix(in srgb,var(--ok2,var(--ok)) var(--mh-backdrop-panel-mix),transparent),transparent var(--mh-backdrop-fade)),radial-gradient(ellipse at left var(--mh-solid-mix),color-mix(in srgb,var(--accent) var(--mh-backdrop-panel-mix),transparent),transparent var(--mh-backdrop-fade)),radial-gradient(ellipse farthest-side at left bottom,transparent var(--mh-solid-mix),var(--c-glow) var(--mh-backdrop-fade),transparent calc(var(--mh-backdrop-fade) + var(--mh-inset))),var(--mh-page-tint);\n"
        "--mh-hover:color-mix(in srgb,var(--c-text) var(--mh-hover-mix),transparent);--mh-line:color-mix(in srgb,var(--c-text) var(--mh-outline),transparent);\n"
        "--mh-dim:color-mix(in srgb,var(--c-text) var(--mh-dim-mix),var(--c-page));--mh-shadow:var(--c-shade);\n"
        "--mh-elevation:0 var(--mh-shadow-y) var(--mh-shadow-blur) var(--mh-shadow)}\n"
        ".mios-glass{background:var(--mh-glass);color:var(--c-text);border:1px solid var(--mh-line);border-radius:var(--mh-rad)}\n"
        "@supports (corner-shape:superellipse(1)){:where(.mios-glass,.mh-top,.mh-ask-row,.mh-ask-row .mh-btn,.mh-drop,.mh-side,.mh-card,.mh-wrap,.mh-banner,.mh-frame){corner-shape:superellipse(var(--mh-corner-k))}}\n"
        + desk + ACCESS_CSS
    )


def glass_css(merged: Json, vendor: Optional[Json] = None) -> str:
    """The shared Portal CSS for the layered SSOT: glass_tokens and style_tokens through glass_css_of."""
    from mios_pipe.routing import portal_home
    return glass_css_of(portal_home.glass_tokens(merged), style_tokens(merged, vendor))


def roles_css(merged: Optional[Json] = None) -> str:
    """The [colors] roles every Portal page reads, as one :root rule (--bg, --fg, --panel, --accent, --ok, --bad, ...);
    "" without a palette. Only #hex values pass."""
    import mios_toml
    c = mios_toml.colors(merged)
    roles = {"--bg": c.get("bg"), "--fg": c.get("fg"),
             "--panel": c.get("accent"), "--accent": c.get("cursor"),
             "--ok": c.get("success"), "--bad": c.get("error"),
             "--mut": c.get("subtle") or c.get("muted"),
             "--silver": c.get("silver"), "--earth": c.get("earth"),
             "--warn": c.get("warning") or c.get("ansi_11_bright_yellow"),
             "--info": c.get("info") or c.get("ansi_12_bright_blue"),
             "--ok2": c.get("ansi_10_bright_green") or c.get("success"),
             "--rust": c.get("ansi_13_bright_magenta") or c.get("earth"),
             "--subtle": c.get("subtle") or c.get("muted")}
    decl = ";".join(f"{k}:{v}" for k, v in roles.items() if isinstance(v, str) and re.fullmatch(r"#[0-9A-Fa-f]{3,8}", v))
    return f":root{{{decl}}}" if decl else ""


def glass_head(merged: Optional[Json] = None) -> str:
    """What a Portal page without the home shell puts in its head: the [colors] roles and glass_css in one <style>.
    A failure logs and gives "" (the page still works, unstyled), never an error page."""
    try:
        if merged is None:
            from mios_pipe.routing import portal_home
            merged = portal_home._merged()
        return "<style>" + roles_css(merged) + glass_css(merged) + "</style>"
    except Exception:  # noqa: BLE001
        logging.getLogger("mios-agent-pipe").warning("portal: the shared glass css is unavailable", exc_info=True)
        return ""


def theme_attr(merged: Json) -> str:
    """The data-theme a page without the home shell's script starts in: [theme].mode (light or dark)."""
    from mios_pipe.routing import portal_home
    return "light" if portal_home.glass_tokens(merged).get("theme") == "light" else "dark"


glass_router = APIRouter()


@glass_router.get("/portal/glass.css")
async def portal_glass_css(request: Request) -> Response:
    """The [colors] projection and glass_css as one stylesheet (no secret in it: open without a sign-in), ETag-revalidated."""
    from mios_pipe.routing import portal_home
    merged = portal_home._merged()
    body = (roles_css(merged) + glass_css(merged)).encode()
    tag = '"' + hashlib.sha256(body).hexdigest()[:32] + '"'
    if request.headers.get("if-none-match") == tag:
        return Response(status_code=304, headers={"ETag": tag})
    return Response(body, media_type="text/css", headers={"ETag": tag, "Cache-Control": "no-cache"})
