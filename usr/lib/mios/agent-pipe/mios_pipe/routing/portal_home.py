# AI-hint: The MiOS Portal home's server side (the page itself is Bun/TS: usr/lib/mios/ts/portal -> usr/share/mios/portal/home.js). Serves the Cockpit-style shell at / when [portal.home].enabled, GET /portal/home.json (a whitelisted projection of the layered SSOT plus live probes: tailnet, [units], AI lanes, web apps, this machine's system information, file systems, interfaces, containers and login accounts, whether the other machines' Portals answer, the operator's published `miosd sessions --list` inventory), GET /portal/home/stats (this machine's quick stats for the Overview of every Portal of the mesh: counts only, readable cross-origin with the person's session by an https page of this tailnet's MagicDNS suffix or the public host, CORS with credentials), GET /portal/home/desktops (one host's [remote.sessions] targets via `miosd remote-session` (a [nanokvm].devices host: its AI Mode and NanoKVM viewer https pages instead), its IDE (code-server) row included, and `mios-rdp windows-sessions` for Windows hosts), the bundle, and a plain list of the services for a browser without JavaScript. Never sends a credential, identity file or probe list to the browser.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, /usr/lib/mios/agent-pipe/mios_pipe/portal_status.py, /usr/lib/mios/ts/portal/facts.ts, /usr/share/mios/portal/home.js, src/mios-rs/miosd/src/sessions.rs (miosd sessions --publish), /usr/lib/mios/agent-pipe/test_mios_portal_home.py, /usr/share/mios/mios.toml, mios.toml [portal.home] [tailscale.serve] [units] [remote.sessions] [nanokvm], /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py (style_tokens), /usr/lib/mios/ts/portal/mesh.ts (the Overview that reads GET /portal/home/stats), /usr/lib/mios/agent-pipe/mios_pipe/auth.py (MESH_READS)
# AI-functions: home_config, mesh_limits, ssot_facts, nanokvm_devices, nanokvm_desktops, glass_frost, glass_tokens, boot_payload, shell_html, parse_tailnet, parse_units, parse_sessions, app_probe_targets, system_facts, parse_volumes, volumes, parse_interfaces, containers, accounts, portal_probe_targets, read_sessions, collect_probes, collect_facts, host_index, catalogue_roles, desktop_facts, quick_stats, mesh_suffixes, origin_allowed, portal_origins, desktop_place, cors_headers, home_enabled, plain_list, shell_response, home_page

from __future__ import annotations

import asyncio
import grp
import hashlib
import html
import json
import logging
import os
from mios_pipe.kernel.config import env_str   # noqa: E402
import pwd
import re
import time
from typing import Any, Awaitable, Callable, Optional

import httpx
from fastapi import APIRouter, Request
from fastapi.responses import HTMLResponse, JSONResponse, RedirectResponse, Response
from mios_pipe.routing import portal_assets, portal_glass, portal_person

from mios_pipe.routing.portal_guacamole import (guacamole_bindings, guacamole_client_binding,  # noqa: F401  (re-exported)
                                                guacamole_target_available, guacamole_target_roles,
                                                portal_desktop_href, private_browser_host_portal)

log = logging.getLogger("mios-agent-pipe")

FACTS_OBJECT = "mios.portal.home.facts"
DESKTOPS_OBJECT = "mios.portal.home.desktops"
_LIB = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", ".."))
_TREE = os.path.normpath(os.path.join(_LIB, "..", "..", ".."))
BUNDLE = os.path.join(_TREE, "usr", "share", "mios", "portal", "home.js")
WALLPAPER = os.path.join(_TREE, "usr", "share", "mios", "branding", "living-wallpaper.html")
# Fixed safety bounds on what the server reads back, not display choices.
_MAX_SNAPSHOT, _MAX_OUT, _MAX_LIST, _MAX_TEXT = 1 << 20, 1 << 20, 64, 200
_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:@%-]{0,252}")
_ID = re.compile(r"[a-z0-9][a-z0-9_-]{0,63}")
_WINDOWS_BACKENDS = ("windows-interop", "native-windows")

Json = dict[str, Any]


def _text(value: Any, limit: int = _MAX_TEXT) -> str:
    return value[:limit] if isinstance(value, str) else ""


def _program(merged: Json, value: Any) -> str:
    """An executable path from the SSOT, "" when it is not one. A value that names another key
    (`${MIOS_*}`) is resolved from `merged` first, and the RESOLVED value must be an absolute
    path of plain text: a reference to nothing, a composed reference, a relative name or a control character is refused."""
    text = _text(value, 256)
    if "${" in text:
        # Like the Rust readers: only a value that is wholly ONE reference resolves;
        # a composed one (`${X}/../sh`) is refused before expansion.
        if not re.fullmatch(r"\$\{MIOS_[A-Z0-9_]+\}", text):
            return ""
        import mios_toml
        try:
            text = mios_toml.expand_refs(merged, text)
        except mios_toml.LayerError:
            return ""
    if not text.startswith("/") or any(ch < " " or ch == "\x7f" for ch in text):
        return ""
    return text


def _name(value: Any) -> str:
    s = _text(value, 253).rstrip(".")
    return s if _NAME.fullmatch(s) else ""


def _strs(value: Any, limit: int = _MAX_LIST) -> list[str]:
    return [v[:_MAX_TEXT] for v in value[:limit] if isinstance(v, str)] if isinstance(value, list) else []


def _table(data: Any, *path: str) -> Json:
    for part in path:
        data = data.get(part) if isinstance(data, dict) else None
    return data if isinstance(data, dict) else {}


def _str_map(value: Any) -> dict[str, str]:
    return {str(k): v[:_MAX_TEXT] for k, v in value.items() if isinstance(v, str)} if isinstance(value, dict) else {}


def home_config(merged: Json) -> Optional[Json]:
    """[portal.home] validated, or None (/ is then a plain list of the services) when a required key is missing or mistyped."""
    h = _table(merged, "portal", "home")
    ints = ("refresh_s", "cache_s", "phone_max_px", "desktops_cache_s")
    if h.get("enabled") is not True or not isinstance(h.get("title"), str) or type(h.get("hosts_show_offline")) is not bool:
        return None
    if any(type(h.get(k)) is not int or h[k] < 0 for k in ints) or h["refresh_s"] < 1:
        return None
    timeout = h.get("probe_timeout_s")
    if isinstance(timeout, bool) or not isinstance(timeout, (int, float)) or not 0 < timeout <= 30:
        return None
    nav = [{"id": n["id"], "label": n["label"][:_MAX_TEXT], "group": _text(n.get("group")), "services": _strs(n.get("services")),
            "cockpit": _text(n.get("cockpit")) if re.fullmatch(r"(/[a-z][a-z-]*)+", _text(n.get("cockpit"))) else ""}
           for n in h.get("nav") or []
           if isinstance(n, dict) and isinstance(n.get("id"), str) and _ID.fullmatch(n["id"]) and isinstance(n.get("label"), str)]
    if not nav or not isinstance(h.get("lanes"), list) or not isinstance(h.get("hide_apps"), list):
        return None
    return {"title": h["title"][:_MAX_TEXT], "refresh_s": h["refresh_s"], "cache_s": h["cache_s"],
            "desktops_cache_s": h["desktops_cache_s"], "probe_timeout_s": float(timeout),
            "phone_max_px": h["phone_max_px"], "nav": portal_person.nav(nav), "lanes": _strs(h["lanes"]), "hide_apps": _strs(h["hide_apps"]),
            "labels": _str_map(h.get("labels")), "category_labels": _str_map(h.get("category_labels")),
            "app_paths": {k: v for k, v in _str_map(h.get("app_paths")).items() if v.startswith("/")},
            "hosts_show_offline": h["hosts_show_offline"], "pins": portal_person.pins(_strs(h.get("pins"))),
            "mesh_stats": h.get("mesh_stats") is True, "live_desktops": h.get("live_desktops") is True,
            "history_samples": mesh_limits(merged)[1]}


_VENDOR_HOME: list[Json] = []


def mesh_limits(merged: Json) -> tuple[int, int]:
    """[portal.home].mesh_limits = [preflight Access-Control-Max-Age in s (0..86400), history samples a chart keeps
    (2..10000)]: the layered value when both items are in range, else the vendor's; (0, 2) when neither is (no cached
    preflight, the shortest line)."""
    if not _VENDOR_HOME:
        import mios_toml
        try:
            _VENDOR_HOME.append(_table(mios_toml.load_vendor(), "portal", "home"))
        except Exception:  # noqa: BLE001 -- no vendor file: the fallback below
            _VENDOR_HOME.append({})
    for table in (_table(merged, "portal", "home"), _VENDOR_HOME[0]):
        v = table.get("mesh_limits")
        if (isinstance(v, list) and len(v) == 2 and all(type(x) is int for x in v)
                and 0 <= v[0] <= 86400 and 2 <= v[1] <= 10000):
            return v[0], v[1]
    return 0, 2


def ssot_facts(merged: Json, home: Json) -> Json:
    """The browser's view of the SSOT: ports, categories, serve routes (no credential names, no probe
    lists), named services, [urls], [units], configured peers (no identity files) and [portal.home]."""
    ports_raw = _table(merged, "ports")
    ports = {k: v for k, v in ports_raw.items() if type(v) is int}
    cats = {name: {"members": _strs(c.get("members")), "doc": _text(c.get("doc"), 600)}
            for name, c in _table(ports_raw, "categories").items() if isinstance(c, dict)}
    serve = _table(merged, "tailscale", "serve")
    dflt = _table(serve, "defaults")
    routes = {rid: {"enabled": r.get("enabled") is True, "proto": _text(r.get("proto", dflt.get("proto")), 16),
                    "path": _text(r.get("path", dflt.get("path")), 200),
                    "front_door": r.get("front_door") is True, "upstream": _text(r.get("upstream"), 64),
                    "require_auth": r.get("require_auth") is True}
              for rid, r in _table(serve, "routes").items() if isinstance(r, dict)}
    svc = _table(merged, "tailscale", "services")
    items = {label: {"enabled": s.get("enabled") is True, "routes": _strs(s.get("routes"))}
             for label, s in svc.items() if isinstance(s, dict) and _ID.fullmatch(label)}
    sessions = _table(merged, "terminal", "sessions")
    peers = [{"node": _name(p.get("node")), "label": _text(p.get("label")), "backend": _text(p.get("backend"), 32),
              "address": _name(p.get("address"))}
             for p in (sessions.get("peers") or [])[:_MAX_LIST] if isinstance(p, dict) and _name(p.get("node"))]
    remote = _table(merged, "remote", "sessions")
    public = _text(_table(merged, "portal").get("public_host"), 253)
    # A [quadlets.scope] user unit runs under a person's systemd, which the Portal cannot ask, and the system's one
    # answers for a copy of it that never starts: such a service is judged by its own page's answer alone.
    scope = _table(merged, "quadlets", "scope")
    personal = {f"{u}.service" for u in _strs(scope.get("user"))}
    kvm = _table(merged, "nanokvm")
    ai_mode = _table(kvm, "ai_mode")
    port = ai_mode.get("port")
    vport = _table(kvm, "viewer").get("port")
    hdmi = _table(kvm, "hdmi")
    k3s = _table(merged, "k3s")
    workloads = {name: {"tailscale_service": _text(w.get("tailscale_service"), 64),
                        "port_key": _text(w.get("port_key"), 64),
                        "class": _text(w.get("class"), 8)}
                 for name, w in _table(k3s, "workloads").items() if isinstance(w, dict) and _ID.fullmatch(name)}
    per_blade = {name: _text(reason, 240) for name, reason in _table(k3s, "per_blade").items() if _ID.fullmatch(name)}
    return {"home": {k: home[k] for k in ("title", "refresh_s", "phone_max_px", "nav", "lanes", "hide_apps", "labels",
                                          "category_labels", "app_paths", "hosts_show_offline", "pins",
                                          "probe_timeout_s", "mesh_stats", "live_desktops", "history_samples")},
            "public_host": env_str("MIOS_PUBLIC_HOST", "").strip() or public,
            "ports": ports, "port_categories": cats,
            "serve": {"enabled": serve.get("enabled") is True, "routes": routes},
            "services": {"enabled": svc.get("enabled") is True, "items": items},
            "cluster": {"workloads": workloads, "per_blade": per_blade},
            "urls": _str_map(_table(merged, "urls")), "units": {k: u for k, u in _str_map(_table(merged, "units")).items() if u not in personal},
            "peers": peers, "host_tags": _strs(svc.get("host_tags")), "node_os": _strs(sessions.get("node_os")),
            "remote_sessions": remote.get("enabled") is True,
            # [nanokvm]: the KVM devices on the tailnet and their AI Mode page; no account, no config path.
            "nanokvm": {"title": _text(ai_mode.get("title")), "port": port if type(port) is int and 0 < port < 65536 else None,
                        "embedded": ai_mode.get("embedded") is True,
                        "viewer_port": vport if type(vport) is int and 0 < vport < 65536 else None,
                        "devices": [d for d in map(_name, _strs(kvm.get("devices"))) if d] if kvm.get("enabled") is True else [],
                        "hdmi": {"capture_modes": _strs(hdmi.get("capture_modes")),
                                 "preferred": _text(hdmi.get("preferred"), 32),
                                 "video_modes": _strs(hdmi.get("video_modes")),
                                 "passthrough_vrr": hdmi.get("passthrough_vrr") if type(hdmi.get("passthrough_vrr")) is int else 0}}}


# Hyprglass' own fallbacks (hyprglass src/BuiltInPresets.hpp), the subset the page draws, copied from mios-gen's
# HYPRGLASS_{DARK,LIGHT,GLOBAL}_DEFAULTS and HYPRGLASS_BUILTIN_GLASS (tools/native/mios-gen/src/render.rs, hypr3d_glass);
# test_mios_portal_home.py reads those tables and fails when these drift from them.
_HYPRGLASS_TONED = {"dark": {"brightness": 0.82, "contrast": 0.90, "saturation": 0.80},
                    "light": {"brightness": 1.12, "contrast": 0.92, "saturation": 0.85}}
_HYPRGLASS_GLOBAL = {"blur_strength": 2.0, "blur_iterations": 3.0, "fresnel_strength": 0.6, "specular_strength": 0.8,
                     "bevel_strength": 0.0, "bevel_size": 6.0, "bevel_angle": 315.0, "bevel_shadow": 0.0, "specular_angle": 0.0}
_HYPRGLASS_GLASS = {"blur_strength": 1.0, "blur_iterations": 2.0, "fresnel_strength": 0.4, "specular_strength": 0.8}
# The page's glass terms; the toned ones (brightness, contrast, saturation) usually live in a theme table.
_GLASS_KEYS = ("blur_strength", "blur_iterations", "specular_strength", "specular_angle", "bevel_strength", "bevel_shadow",
               "bevel_size", "bevel_angle", "fresnel_strength", "brightness", "contrast", "saturation")
# A palette role of a theme table (palette_<role>, <role>_alpha) and what it falls back to, as the Portal chrome
# (portal-autoconfig.cfg.tmpl miosGlassColour) and the shell (Glass.qml rimHex) read it: tint bg, bevel fg, rim subtle.
_GLASS_ROLES = {"tint": ("bg", 0.0), "bevel": ("fg", 1.0), "fresnel": ("subtle", 1.0)}


def _number(value: Any) -> Optional[float]:
    return float(value) if isinstance(value, (int, float)) and not isinstance(value, bool) else None


def _hyprglass_preset(merged: Json) -> tuple[list[Json], bool, Json]:
    """The default preset's `inherits` chain of SSOT presets, whether it ends in hyprglass' built-in `glass`, and the
    plugin config: resolved the way hyprglass (and mios-gen's hypr3d_glass) resolves a preset."""
    glass = _table(merged, "desktop", "hyprland", "hyprglass")
    config, presets = _table(glass, "config"), _table(glass, "presets")
    chain: list[Json] = []
    builtin = False
    name = config.get("default_preset") if isinstance(config.get("default_preset"), str) else "mios"
    while isinstance(name, str) and len(chain) < 8:
        preset = presets.get(name)
        if not isinstance(preset, dict):
            builtin = name == "glass"
            break
        chain.append(preset)
        name = preset.get("inherits")
    return chain, builtin, config


def _glass_theme(chain: list[Json], builtin: bool, config: Json, colors: Json, theme: str) -> Json:
    """One glass theme (dark or light): every term the page draws, and the palette roles as [colors] names."""
    def resolve(key: str) -> float:
        for preset in chain:
            for table in (_table(preset, theme), preset):
                if _number(table.get(key)) is not None:
                    return _number(table[key])
        if builtin and key in _HYPRGLASS_GLASS:
            return _HYPRGLASS_GLASS[key]
        for table in (_table(config, theme), config):
            if _number(table.get(key)) is not None:
                return _number(table[key])
        return _HYPRGLASS_TONED[theme].get(key, _HYPRGLASS_GLOBAL.get(key, 0.0))

    out: Json = {key: round(resolve(key), 4) for key in _GLASS_KEYS}
    for role, (fallback, alpha) in _GLASS_ROLES.items():
        name, level = fallback, alpha
        for preset in chain:
            look = _table(preset, theme)
            if isinstance(look.get("palette_" + role), str):
                name = look["palette_" + role]
                level = _number(look.get(role + "_alpha"))
                level = alpha if level is None else level
                break
        out[role] = {"name": name if isinstance(colors.get(name), str) and re.fullmatch(r"[a-z][a-z0-9_]{0,40}", name) else fallback,
                     "alpha": round(min(max(level, 0.0), 1.0), 4)}
    return out


def glass_frost(strength: float, iterations: float) -> float:
    """Hyprglass' frost as one gaussian: blur_iterations passes of a kernel blur_strength x 12 device px wide (sigma a
    third of it) are sigma 4 x blur_strength x sqrt(blur_iterations) device px -- the one formula mios-gen gives the
    window controls tab (pill_blur_sigma) and the Hypr3D room (blur_sigma), and the Portal chrome its panels."""
    return round(4.0 * max(strength, 0.0) * min(max(iterations, 1.0), 5.0) ** 0.5, 4)


def glass_tokens(merged: Json) -> Json:
    """The page's glass: the [theme.shell] design language (a panel's corner, its padding, the fill and outline) and the
    desktop's own glass, the hyprglass default preset ([desktop.hyprland.hyprglass.presets.mios], its `inherits` chain
    resolved down to hyprglass' built-in `glass`) for the dark and the light glass theme: frost sigma (device px),
    specular streak, bevel ring, fresnel rim and tint, the edge pass gain and width, and the theme [theme].mode starts in."""
    shell = _table(merged, "theme", "shell")
    pstyle = _table(merged, "theme", "portal_style")
    # Portal style values only fill gaps on older hosts. All viewports share the desktop window corner.
    decoration = _table(merged, "desktop", "hyprland", "config", "decoration")
    states = _table(shell, "glass_states")
    fallback = {
        "radius": (decoration.get("rounding"), pstyle.get("radius_px"), pstyle.get("rad_px")),
        "inset": (shell.get("inset_px"), pstyle.get("inset_px")),
        "dock_height": (shell.get("dock_height_px"),),
        "edge_margin": (shell.get("edge_margin_px"),),
        "fill": (states.get("focused_pct"), shell.get("fill_opacity_pct"), pstyle.get("fill_opacity_pct"), pstyle.get("fill_pct")),
        "outline": (shell.get("outline_opacity_pct"), pstyle.get("outline_opacity_pct"), pstyle.get("outline_pct")),
        "page": (_table(merged, "theme", "web").get("page_opacity_pct"),),
    }
    out: Json = {}
    for key, choices in fallback.items():
        for value in choices:
            if type(value) is int and value >= 0:
                out[key] = value
                break
    power = _number(shell.get("corner_power"))
    if power is not None and 2 <= power <= 10:
        out["corner_power"] = power
    chain, builtin, config = _hyprglass_preset(merged)
    if not chain:
        return out
    colors = _table(merged, "colors")
    themes = {theme: _glass_theme(chain, builtin, config, colors, theme) for theme in ("dark", "light")}
    for look in themes.values():
        look["frost"] = glass_frost(look["blur_strength"], look["blur_iterations"])
    mode = _table(merged, "theme").get("mode")
    default = config.get("default_theme") if config.get("default_theme") in themes else "dark"
    out.update(themes, theme=mode if mode in themes else default,
               edge_pass=round(min(max(_number(config.get("edge_pass")) or 0.0, 0.0), 4.0), 4),
               edge_width=round(min(max(_number(config.get("edge_pass_width")) or 0.0, 0.0), 256.0), 4))
    return out


def wallpaper_params(merged: Json) -> Json:
    """Project only the wallpaper palette/motion query contract, never paths or user data."""
    branding = _table(merged, "branding")
    if branding.get("living_wallpaper") is not True or branding.get("living_wallpaper_mode") != "shader":
        return {}
    palette = _table(merged, "colors")
    theme = _table(merged, "theme", "wallpaper")
    motion = _table(theme, "motion")
    native = _table(theme, "native")
    params: Json = {}
    for slot in range(16):
        entries = [v for k, v in palette.items() if k.startswith(f"ansi_{slot}_")]
        if len(entries) != 1 or not isinstance(entries[0], str) or not re.fullmatch(r"#[\dA-Fa-f]{6}", entries[0], re.ASCII):
            return {}
        params[f"a{slot}"] = entries[0][1:]
    for role in ("bg", "fg"):
        value = palette.get(role)
        if not isinstance(value, str) or not re.fullmatch(r"#[\dA-Fa-f]{6}", value, re.ASCII):
            return {}
        params[role] = value[1:]
    for key, value, low, high in (
        ("fps", theme.get("framerate"), 1, 240),
        ("mobileFps", theme.get("edge_mobile_fps"), 1, 30),
        ("speed", motion.get("speed"), 0, 10),
        ("dpr", motion.get("dpr_cap"), 0.25, 8),
        ("sim", motion.get("sim_scale"), 0.05, 2),
        ("nativeSim", native.get("sim_scale"), 0.05, 2),
        ("n", motion.get("emitters"), 1, 24),
    ):
        number = _number(value)
        if number is None or not low <= number <= high:
            return {}
        params[key] = number
    weights = motion.get("weights")
    if not isinstance(weights, list) or len(weights) != 16:
        return {}
    for slot, value in enumerate(weights):
        number = _number(value)
        if number is None or not 0 <= number <= 1:
            return {}
        params[f"w{slot}"] = number
    return params


def boot_payload(home: Json, user: str, host: str, merged: Optional[Json] = None) -> Json:
    """What the shell renders before the first facts: title, user, host, navigation, pins, breakpoint, cadence, theme,
    glass and the [theme.portal_style] tokens (portal_glass.style_tokens); style_stale ({file, missing}) when the installed
    vendor mios.toml lacks keys the Portal was built with (portal_glass.style_health: the Overview names them)."""
    return {"title": home["title"], "user": user, "host": host, "nav": home["nav"], "pins": home["pins"],
            "phone_max_px": home["phone_max_px"], "refresh_s": home["refresh_s"],
            "mode": _text(_table(merged or {}, "theme").get("mode"), 8), "glass": glass_tokens(merged or {}),
            "style": portal_glass.style_tokens(merged or {}),
            "wallpaper": wallpaper_params(merged or {}),
            **({"style_stale": stale} if (stale := portal_glass.style_health()) else {})}


def plain_list(services: list[Json]) -> str:
    """The services of this machine as links: all a browser without JavaScript can show."""
    items = "".join(f'<li><a href="{html.escape(s["url"], quote=True)}">{html.escape(s["name"])}</a></li>' for s in services)
    return f"<h1>Services on this machine</h1><ul>{items}</ul>" if items else "<h1>No service runs on this machine</h1>"


def shell_html(theme_css: str, theme_color: str, boot: Json, plain: str = "") -> str:
    """The page: PWA heads, the [colors] projection, #mh-boot (</script>-safe), the deferred bundle, and plain without JavaScript."""
    data = json.dumps(boot, separators=(",", ":")).replace("<", "\\u003c").replace(">", "\\u003e").replace("&", "\\u0026")
    color = f'<meta name="theme-color" content="{theme_color}">' if re.fullmatch(r"#[0-9A-Fa-f]{3,8}", theme_color or "") else ""
    title = re.sub(r"[<>&\"]", "", str(boot.get("title") or ""))
    return ('<!DOCTYPE html>\n<html lang="en"><head><meta charset="utf-8">'
            '<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">'
            f"<title>{title}</title>"
            '<link rel="manifest" href="/portal/manifest.webmanifest">' + color +
            '<meta name="mobile-web-app-capable" content="yes"><meta name="apple-mobile-web-app-capable" content="yes">'
            '<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">'
            f'<meta name="apple-mobile-web-app-title" content="{title}">'
            '<meta name="color-scheme" content="dark light">'
            '<link rel="icon" href="/portal/icon.svg" type="image/svg+xml"><link rel="icon" type="image/png" sizes="192x192" href="/portal/icon-192.png">'
            '<link rel="apple-touch-icon" sizes="192x192" href="/portal/icon-192.png">'
            + theme_css + portal_assets.INSTALLED_WINDOW_HEAD
            + '</head><body><div id="mh-root"><noscript>' + plain + '</noscript></div>'
            f'<script type="application/json" id="mh-boot">{data}</script>'
            '<script src="/portal/home.js" defer></script></body></html>')


def parse_tailnet(raw: str) -> Optional[Json]:
    """`tailscale status --json` reduced to names, MagicDNS names, OS, tags, online and the first address."""
    try:
        doc = json.loads(raw)
    except ValueError:
        return None
    if not isinstance(doc, dict):
        return None

    def node(p: Any) -> Optional[Json]:
        if not isinstance(p, dict) or not _name(p.get("HostName")):
            return None
        ips = _strs(p.get("TailscaleIPs"), 4)
        return {"name": _name(p.get("HostName")), "dns_name": _name(p.get("DNSName")), "os": _text(p.get("OS"), 32),
                "tags": _strs(p.get("Tags"), 16), "online": p.get("Online") is True,
                "address": next((ip for ip in ips if "." in ip), ips[0] if ips else "")}

    peers = [n for n in (node(p) for p in list((doc.get("Peer") or {}).values())[:_MAX_LIST]) if n]
    suffix = _name(doc.get("MagicDNSSuffix")) or _name(_table(doc, "CurrentTailnet").get("MagicDNSSuffix"))
    return {"suffix": suffix, "self": node(doc.get("Self")), "peers": peers}


def parse_units(raw: str) -> dict[str, Json]:
    """`systemctl show` blocks -> {unit: state}. unmet: the start conditions of a unit that was skipped for them."""
    out: dict[str, Json] = {}
    for block in raw.split("\n\n"):
        kv = dict(line.split("=", 1) for line in block.splitlines() if "=" in line)
        unit = kv.get("Id", "")
        if unit:
            out[unit] = {"load": kv.get("LoadState", ""), "active": kv.get("ActiveState", ""),
                         "sub": kv.get("SubState", ""), "file": kv.get("UnitFileState", ""), "desc": _text(kv.get("Description")),
                         "result": _text(kv.get("Result"), 32), "unmet": []}
            # ConditionResult is also "no" before the first start, when ConditionTimestampMonotonic is still 0.
            if kv.get("ConditionResult") == "no" and kv.get("ConditionTimestampMonotonic", "0") != "0":
                out[unit]["unmet"] = re.findall(r"^Condition([A-Za-z]+=\S.*)$", _read(kv.get("FragmentPath", "")), re.M)[:3] or ["a start condition"]
    return out


def _read(path: str, limit: int = 1 << 18) -> str:
    try:
        with open(path, "rb") as fh:
            return fh.read(limit).decode("utf-8", "replace")
    except (OSError, ValueError):
        return ""


def system_facts() -> Json:
    """What this machine is, and its counters since boot (the page turns two readings into a rate)."""
    out: Json = {"kernel": os.uname().release}
    release = re.search(r'^PRETTY_NAME="?([^"\n]+)', _read("/etc/os-release"), re.M)
    cpu = re.search(r"^model name\s*:\s*(.+)$", _read("/proc/cpuinfo", 8192), re.M)
    vendor, product, board = (_read(f"/sys/class/dmi/id/{k}", 200).strip() for k in ("sys_vendor", "product_name", "board_name"))
    if re.match(r"(?i)system product|to be filled|default string|$", product):  # a self-built machine is known by its board
        product = board
    out.update({k: _text(v) for k, v in (("os", release and release.group(1)), ("cpu_model", cpu and cpu.group(1)),
                                        ("model", f"{vendor} {product}".strip())) if v})
    ticks = [int(v) for v in _read("/proc/stat", 4096).split("\n", 1)[0].split()[1:9] if v.isdigit()]
    if len(ticks) >= 5:
        out["cpu_ticks"] = [sum(ticks) - ticks[3] - ticks[4], sum(ticks)]  # busy = not idle and not waiting for a disk
    mem = dict(re.findall(r"^(Swap(?:Total|Free)):\s+(\d+)", _read("/proc/meminfo"), re.M))
    if int(mem.get("SwapTotal", 0)):
        out["swap_used_pct"] = round(100 - 100 * int(mem.get("SwapFree", 0)) / int(mem["SwapTotal"]))
    net = [v.split() for k, v in re.findall(r"^\s*(\S+):(.+)$", _read("/proc/net/dev"), re.M) if os.path.exists(f"/sys/class/net/{k}/device")]
    out["net_bytes"] = [sum(int(v[0]) for v in net), sum(int(v[8]) for v in net)]
    disks = [v for v in (line.split() for line in _read("/proc/diskstats").splitlines())
             if len(v) > 9 and os.path.exists(f"/sys/block/{v[2]}/device")]
    out["disk_bytes"] = [512 * sum(int(v[5]) for v in disks), 512 * sum(int(v[9]) for v in disks)]
    return out


_LOCAL_FS = ("btrfs", "ext4", "f2fs", "vfat", "xfs", "zfs")
_NETWORK_FS = ("9p", "ceph", "cifs", "fuse.ceph", "fuse.sshfs", "glusterfs", "nfs", "nfs4", "smb3", "virtiofs")


def parse_volumes(mountinfo: str) -> list[Json]:
    """/proc/self/mountinfo -> one row per device (its shortest mount point) and per network mount, sizes still unknown."""
    rows: dict[str, Json] = {}
    for line in mountinfo.splitlines():
        left, _, right = line.partition(" - ")
        a, b = left.split(), right.split()
        if len(a) < 5 or len(b) < 2 or b[0] not in _LOCAL_FS + _NETWORK_FS:
            continue
        mount = a[4].replace("\\040", " ")
        if b[1] not in rows or len(mount) < len(rows[b[1]]["mount"]):
            rows[b[1]] = {"mount": mount[:_MAX_TEXT], "source": b[1][:_MAX_TEXT], "type": b[0], "size_gb": None, "used_pct": None,
                          "network": b[0] in _NETWORK_FS}
    return sorted(rows.values(), key=lambda v: v["mount"])[:_MAX_LIST]


def volumes() -> list[Json]:
    """The mounted file systems with their use. A network one is never measured: a dead server would hang the call."""
    rows = parse_volumes(_read("/proc/self/mountinfo"))
    for v in rows:
        if v["network"]:
            continue
        try:
            st = os.statvfs(v["mount"])
        except OSError:
            continue
        if st.f_blocks:
            used = st.f_blocks - st.f_bfree
            v.update(size_gb=round(st.f_blocks * st.f_frsize / 1e9), used_pct=round(100 * used / max(1, used + st.f_bavail)))
    return rows


def parse_interfaces(raw: bytes) -> Optional[list[Json]]:
    """`ip -j -s address` -> the interfaces a person knows: no loopback, no container ends; global addresses only."""
    try:
        doc = json.loads(raw)
    except ValueError:
        return None
    out = []
    for i in doc if isinstance(doc, list) else []:
        name = _text(i.get("ifname"), 32) if isinstance(i, dict) else ""
        if not name or i.get("link_type") == "loopback" or name.startswith("veth"):
            continue
        stats = _table(i, "stats64")
        speed = _read(f"/sys/class/net/{name}/speed", 16).strip() if "/" not in name else ""
        up = i.get("operstate") == "UP" or (i.get("operstate") == "UNKNOWN" and "UP" in (i.get("flags") or []))
        out.append({"name": name, "state": "up" if up else "down", "speed_mbps": int(speed) if speed.isdigit() and int(speed) else None,
                    "addresses": [_text(a.get("local"), 64) for a in i.get("addr_info") or [] if isinstance(a, dict) and a.get("scope") == "global"][:8],
                    "rx": int(_table(stats, "rx").get("bytes") or 0), "tx": int(_table(stats, "tx").get("bytes") or 0)})
    return out[:_MAX_LIST]


def containers(podman: Json) -> list[Json]:
    """The Portal's container snapshot as rows: name, state, image and host ports; never its command or environment."""
    ports: dict[str, list[int]] = {}
    for port, c in podman["port"].items():
        ports.setdefault(c["container"], []).append(int(port))
    return [{"name": _text(n, 96), "state": _text(c.get("state"), 32), "image": _text(c.get("image")), "ports": sorted(ports.get(c["container"], []))[:8]}
            for n, c in sorted(podman["name"].items())][:4 * _MAX_LIST]


def accounts(users: Optional[list[Any]] = None, admins: Optional[list[str]] = None) -> list[Json]:
    """The accounts that can sign in here: names and roles from the user database; no password field is read."""
    if admins is None:
        try:
            admins = grp.getgrnam("wheel").gr_mem
        except KeyError:
            admins = []
    out = []
    for u in pwd.getpwall() if users is None else users:
        if os.path.basename(u.pw_shell) in ("nologin", "false", "sync", "halt", "shutdown", "git-shell", "") or 0 < u.pw_uid < 1000 or u.pw_uid >= 60000:
            continue
        out.append({"name": _text(u.pw_name, 64), "full": _text(u.pw_gecos.split(",")[0]), "uid": u.pw_uid, "admin": u.pw_uid == 0 or u.pw_name in admins,
                    "role": "system administrator" if u.pw_uid == 0 else "MiOS system account" if u.pw_name.split("-")[0] == "mios" else "person"})
    return sorted(out, key=lambda a: (a["uid"] == 0, a["name"]))[:_MAX_LIST]


def nanokvm_devices(ssot: Json) -> set[str]:
    """The lower-cased tailnet host names [nanokvm].devices names: KVM devices, never MiOS nodes."""
    return {d.lower() for d in (ssot.get("nanokvm") or {}).get("devices") or []}


def _is_device(host: Json, devices: set[str]) -> bool:
    return bool(devices) and (host["name"].lower() in devices or host["dns_name"].split(".")[0].lower() in devices)


def portal_probe_targets(ssot: Json, tailnet: Optional[Json]) -> dict[str, str]:
    """{MagicDNS name or address: Portal URL} of the MiOS machines that are on, where links.ts portalRoot sends the browser."""
    route = ssot["serve"]["routes"].get("portal") or {}
    front = ssot["serve"]["enabled"] and route.get("enabled") and route.get("proto") == "https" and route.get("front_door")
    out = {}
    devices = nanokvm_devices(ssot)
    for p in (tailnet or {}).get("peers") or []:
        host = p["dns_name"] or p["address"]
        if p["online"] and host and not _is_device(p, devices) and (p["os"].lower() in [o.lower() for o in ssot["node_os"]] or set(p["tags"]) & set(ssot["host_tags"])):
            out[host] = f"https://{p['dns_name']}/login" if front and p["dns_name"] else f"http://{host}:{ssot['ports'].get('agent_pipe')}/login"
    return out


def service_probe_targets(ssot: Json, tailnet: Optional[Json]) -> dict[str, str]:
    """{[tailscale.services] name: its shared address} of every name that carries a web page, whichever machine serves it:
    this machine's own switches say what it offers, not what the mesh does, so each name is asked (links.ts serviceHref)."""
    suffix = str((tailnet or {}).get("suffix") or "").strip(".")
    if not suffix:
        return {}
    routes = ssot["serve"]["routes"]
    return {label: f"https://{label}.{suffix}/" for label, s in ssot["services"]["items"].items()
            if any((routes.get(r) or {}).get("proto") == "https" for r in s["routes"])}


def _sessions(value: Any) -> list[Json]:
    return [{"name": _text(s.get("name"), 96), "windows": s["windows"] if type(s.get("windows")) is int else 0,
             "attached": s.get("attached") is True, **({"unavailable": _text(s["unavailable"])} if isinstance(s.get("unavailable"), str) else {})}
            for s in (value or [])[:_MAX_LIST] if isinstance(s, dict) and isinstance(s.get("name"), str)] if isinstance(value, list) else []


def parse_sessions(raw: bytes, age_s: Optional[int], stale_after_s: int, notes: Optional[dict[str, str]] = None) -> Json:
    """The operator's `miosd sessions --list` snapshot re-whitelisted field by field. notes: [portal.home.node_notes],
    what a machine without MiOS sessions is for, said in place of the error that asking it for sessions gives."""
    notes = notes or {}
    try:
        doc = json.loads(raw)
    except (ValueError, UnicodeDecodeError):
        return _no_sessions("corrupt", "snapshot unreadable")
    if not isinstance(doc, dict) or not isinstance(doc.get("nodes"), list):
        return _no_sessions("corrupt", "snapshot schema mismatch")
    nodes = [{"name": _name(n.get("name")), "address": _name(n.get("address")), "local": n.get("local") is True,
              "online": n.get("online") is True, "note": _text(notes.get(_name(n.get("name")))),
              "error": None if _name(n.get("name")) in notes else _text(n.get("error")) or None, "sessions": _sessions(n.get("sessions"))}
             for n in doc["nodes"][:_MAX_LIST] if isinstance(n, dict) and _name(n.get("name"))]
    systems = [{"selector": _text(s.get("selector"), 96), "label": _text(s.get("label")), "ready": s.get("ready") is True,
                "remote": s.get("remote") is True, "operator": s.get("operator") is True, "error": _text(s.get("error"))}
               for s in (_table(doc, "global").get("systems") or [])[:_MAX_LIST] if isinstance(s, dict)]
    nested = [{"seat": _text(n.get("seat"), 96), "user": _text(n.get("user"), 64), "target": _text(n.get("target"), 96),
               "sessions": _sessions(n.get("sessions"))} for n in (doc.get("nested") or [])[:_MAX_LIST] if isinstance(n, dict)]
    stale = age_s is not None and stale_after_s > 0 and age_s > stale_after_s
    return {"state": "stale" if stale else "ok", "detail": "snapshot stale" if stale else "snapshot fresh",
            "age_s": age_s, "nodes": nodes, "systems": systems, "nested": nested}


def _no_sessions(state: str, detail: str) -> Json:
    return {"state": state, "detail": detail, "age_s": None, "nodes": [], "systems": [], "nested": []}


def app_probe_targets(facts_ssot: Json, merged_urls: dict[str, str]) -> dict[str, tuple[str, int, str]]:
    """{ports key: (scheme, port, path)} for every https serve route and port-templated [urls] entry, minus hide_apps."""
    home, ports = facts_ssot["home"], facts_ssot["ports"]
    hide = set(home["hide_apps"])
    out: dict[str, tuple[str, int, str]] = {}
    for rid, r in facts_ssot["serve"]["routes"].items():
        key = r["upstream"]
        if r["proto"] == "https" and rid not in hide and key not in hide and key in ports:
            out[key] = ("http", ports[key], home["app_paths"].get(key, "/"))
    for ukey, value in merged_urls.items():
        m = re.fullmatch(r"(https?)://(?:localhost|127\.0\.0\.1):\$\{MIOS_PORTS_([A-Z0-9_]+)\}(/\S*)?", value)
        if not m or ukey in hide:
            continue
        key = m.group(2).lower()
        if key in ports and key not in hide:
            out[key] = (m.group(1), ports[key], home["app_paths"].get(key, m.group(3) or "/"))
    return out


async def _run(argv: list[str], timeout: float) -> tuple[int, bytes]:
    """(returncode, stdout) of a probe program; (-1, b"") when it is absent, hangs or overflows."""
    try:
        proc = await asyncio.create_subprocess_exec(*argv, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
                                                    stdin=asyncio.subprocess.DEVNULL)
    except OSError:
        return -1, b""
    try:
        out, _ = await asyncio.wait_for(proc.communicate(), timeout=timeout)
    except asyncio.TimeoutError:
        try:
            proc.kill()
        except ProcessLookupError:
            pass
        return -1, b""
    return (proc.returncode if proc.returncode is not None else -1), (out if len(out) <= _MAX_OUT else b"")


async def _http_probe(client: httpx.AsyncClient, url: str, models: bool, plain: bool = True) -> Json:
    t0 = time.monotonic()
    try:
        r = await client.get(url)
        res: Json = {"ok": r.status_code < 500, "ms": int((time.monotonic() - t0) * 1000), "status": r.status_code}
        if models and r.status_code < 400:
            try:
                data = (r.json() or {}).get("data") or []
                res["models"] = [str(m["id"])[:96] for m in data[:8] if isinstance(m, dict) and m.get("id")]
            except (ValueError, AttributeError):
                pass
        return res
    except (httpx.HTTPError, OSError):
        if plain and url.startswith("https://"):  # tailscale serve proxies plain HTTP; a loopback listener may speak only that
            return await _http_probe(client, "http://" + url[len("https://"):], models)
        return {"ok": False, "ms": int((time.monotonic() - t0) * 1000)}


def _snapshot_dir(merged: Json) -> str:
    return _text(_table(merged, "portal", "status").get("snapshot_dir"), 256)


def _operator_uid(merged: Json) -> Optional[int]:
    name = _table(merged, "identity").get("username")
    try:
        return pwd.getpwnam(name).pw_uid if isinstance(name, str) and name else None
    except KeyError:
        return None


def read_sessions(merged: Json, now: float) -> Json:
    """The operator's inventory from <[portal.status].snapshot_dir>/sessions-<uid>.json, bound to that uid."""
    from mios_pipe.portal_status import _read_bounded  # the producer-snapshot reader: owner, mode, size, no symlink
    base, uid = _snapshot_dir(merged), _operator_uid(merged)
    if not base or uid is None:
        return _no_sessions("unavailable", "configuration missing or invalid")
    raw, state, detail, mtime = _read_bounded(os.path.join(base, f"sessions-{uid}.json"), _MAX_SNAPSHOT, uid)
    if raw is None:
        return _no_sessions(state, detail)
    stale = _table(merged, "portal", "status").get("stale_after_s")
    return parse_sessions(raw, None if mtime is None else max(0, int(now - mtime)), stale if type(stale) is int else 0,
                          _str_map(_table(merged, "portal", "home", "node_notes")))


def _pinned() -> Json:
    """The SSOT with portal_spec's vendor/host pins: snapshot_dir and the operator are never user-tier values."""
    try:
        from mios_pipe.portal_status import _ssot
        doc = _ssot()
        return doc if isinstance(doc, dict) else {}
    except Exception:  # noqa: BLE001 -- fail closed: the inventory reads "unavailable"
        return {}


async def collect_probes(merged: Json, ssot: Json, timeout: float) -> Json:
    """Every live probe at once, each bounded by [portal.home].probe_timeout_s."""
    from mios_pipe.kernel.config import PROBE_VERIFY_TLS
    from mios_pipe.routing import portal as _portal  # host stats from /proc
    loop = _text(_table(merged, "network").get("loopback"), 64)
    units = sorted({u for u in ssot["units"].values() if "${" not in u})
    apps = app_probe_targets(ssot, _str_map(_table(merged, "urls")))
    lanes = {k: ssot["ports"][k] for k in ssot["home"]["lanes"] if k in ssot["ports"]}
    host = loop if ":" not in loop else f"[{loop}]"
    async with httpx.AsyncClient(verify=PROBE_VERIFY_TLS, timeout=timeout, follow_redirects=False) as client:
        lane_jobs = {k: _http_probe(client, f"http://{host}:{p}/v1/models", True) for k, p in lanes.items()} if loop else {}
        app_jobs = {k: _http_probe(client, f"{s}://{host}:{p}{path}", False) for k, (s, p, path) in apps.items()} if loop else {}
        keys = list(lane_jobs) + list(app_jobs)
        async def mesh() -> tuple[Optional[Json], Json, Json]:
            """The tailnet, then whether each other machine's sign-in page answers; no session goes with the question."""
            rc, out = await _run(["tailscale", "status", "--json"], timeout)
            tailnet = parse_tailnet(out.decode("utf-8", "replace")) if rc == 0 else None
            urls = portal_probe_targets(ssot, tailnet)
            shared = service_probe_targets(ssot, tailnet)
            got = await asyncio.gather(*(_http_probe(client, u, False) for u in urls.values()),
                                       *(_http_probe(client, u, False, plain=False) for u in shared.values()))
            return tailnet, dict(zip(urls, got)), dict(zip(shared, got[len(urls):]))

        results = await asyncio.gather(mesh(),
                                       _run(["systemctl", "show", *(a for p in _UNIT_PROPERTIES for a in ("-p", p)), "--", *units], timeout) if units else _none(),
                                       asyncio.to_thread(lambda: read_sessions(_pinned(), time.time())),
                                       _run(["systemctl", "list-units", "--state=failed", "--plain", "--no-legend", "--full"], timeout),
                                       _run(["ip", "-j", "-s", "address"], timeout),
                                       asyncio.to_thread(lambda: (system_facts(), volumes(), accounts())), _portal._podman_ps(),
                                       *lane_jobs.values(), *app_jobs.values())
    (tailnet, portals, services), (_rc, u_out), sessions, (failed_rc, failed), (_ip_rc, ip_out), (system, disks, people), podman = results[:7]
    probed = dict(zip(keys, results[7:]))
    return {"host": {**_portal._host_stats(), **system}, "tailnet": tailnet, "portals": portals, "services": services,
            "units": parse_units(u_out.decode("utf-8", "replace")) if u_out else {},
            "failed_units": [line.split()[0][:_MAX_TEXT] for line in failed.decode("utf-8", "replace").splitlines() if line.strip()][:_MAX_LIST] if failed_rc == 0 else None,
            "volumes": disks, "network": parse_interfaces(ip_out), "containers": containers(podman), "accounts": people,
            "lanes": {k: probed[k] for k in lane_jobs}, "apps": {k: probed[k] for k in app_jobs}, "sessions": sessions}


_UNIT_PROPERTIES = ("Id", "LoadState", "ActiveState", "SubState", "UnitFileState", "Description", "Result", "ConditionResult",
                    "ConditionTimestampMonotonic", "FragmentPath")


async def _none() -> tuple[int, bytes]:
    return -1, b""


_CACHE: dict[str, Any] = {}


def _merged() -> Json:
    import mios_toml
    from mios_pipe.kernel.config import overlay_operator_toggles  # what root acts on: mios.html may set the serve toggles
    return overlay_operator_toggles(mios_toml.load_merged())


async def collect_facts(request_host: str, scheme: str, user: str, proxy_ports: list[int],
                        merged: Optional[Json] = None, probes: Optional[Callable[..., Awaitable[Json]]] = None) -> Optional[Json]:
    """The /portal/home.json payload; the SSOT projection and probes are shared for [portal.home].cache_s."""
    merged = _merged() if merged is None else merged
    home = home_config(merged)
    if home is None:
        return None
    now = time.time()
    hit = _CACHE.get("facts")
    if hit and now - hit[0] < home["cache_s"]:
        ssot, probed = hit[1], hit[2]
    else:
        ssot = ssot_facts(merged, home)
        probed = await (probes or collect_probes)(merged, ssot, home["probe_timeout_s"])
        _CACHE["facts"] = (now, ssot, probed)
    return {"object": FACTS_OBJECT, "ts": int(now), "user": user, "request": {"host": request_host, "scheme": scheme},
            "proxy_ports": sorted(proxy_ports), "ssot": ssot, "probes": probed}


def host_index(facts: Json) -> list[Json]:
    """This node and the mesh hosts the browser may ask desktops for: tailnet nodes, configured peers and the
    [nanokvm].devices (role "device"; one off the tailnet is still listed, by name)."""
    tn, out = facts["probes"].get("tailnet") or {}, []
    me = tn.get("self") or {"name": facts["probes"]["host"].get("host") or "", "dns_name": "", "os": "linux", "tags": [], "address": ""}
    out.append({**me, "self": True, "backend": ""})
    out += [{**p, "self": False, "backend": ""} for p in tn.get("peers") or []]
    for peer in facts["ssot"]["peers"]:
        if not any(h["name"].lower() == peer["node"].lower() for h in out):
            out.append({"name": peer["node"], "dns_name": "", "os": "", "tags": [], "address": peer["address"], "self": False,
                        "backend": peer["backend"]})
        else:
            next(h for h in out if h["name"].lower() == peer["node"].lower())["backend"] = peer["backend"]
    devices = nanokvm_devices(facts["ssot"])
    for name in (facts["ssot"].get("nanokvm") or {}).get("devices") or []:
        if not any(_is_device(h, {name.lower()}) for h in out):
            out.append({"name": name, "dns_name": "", "os": "", "tags": [], "address": "", "self": False, "backend": ""})
    for h in out:
        h["role"] = "device" if not h["self"] and _is_device(h, devices) else "node"
    return out


def catalogue_roles(catalogue: Json, host: Json, virt: str) -> list[str]:
    """[remote.sessions].roles a host holds -- tag, peer backend, tailnet OS, or (this node) virtualization;
    none = the default role. Mirrors the catalogue's own rule so the gateway can be named to the resolver."""
    roles = [r for r in catalogue.get("roles") or [] if isinstance(r, dict) and isinstance(r.get("id"), str)]
    held = [r["id"] for r in roles if (r.get("tailscale_tag") and r["tailscale_tag"] in host.get("tags", []))
            or any(t in host.get("tags", []) for t in (r.get("tailscale_tags") or []))
            or (host.get("backend") and host["backend"] in (r.get("peer_backends") or []))
            or (host.get("os") and host["os"] in (r.get("tailscale_os") or []))
            or (host.get("self") and virt and virt in (r.get("virtualization") or []))]
    return held or [r["id"] for r in roles if r.get("default") is True]


def _catalogue_view(catalogue: Json) -> Json:
    entries = [{"id": _text(e.get("id"), 64), "label": _text(e.get("label")), "type": _text(e.get("type"), 16),
                "transports": _strs(e.get("transports"), 16), **({"delivery": _strs(e.get("delivery"), 4)} if e.get("delivery") else {})}
               for e in catalogue.get("entries") or [] if isinstance(e, dict)]
    transports = [{"id": _text(t.get("id"), 32), "label": _text(t.get("label"))} for t in catalogue.get("transports") or []
                  if isinstance(t, dict) and t.get("enabled", True) is not False]
    return {"entries": entries, "transports": transports}


_TARGET_KEYS = ("entry", "label", "transport", "host", "session", "account", "app", "rdp_file", "rdp_file_mobile", "browser", "note", "warning",
                "tunnel", "local", "client_label", "client")
NANOKVM_VIEWER = "NanoKVM viewer"


def nanokvm_desktops(facts: Json, host: Json) -> Json:
    """A [nanokvm].devices host's targets: its AI Mode page and the NanoKVM viewer. With [nanokvm.viewer].port (the
    `tailscale serve` front, tailnet certificate) both go to https://<MagicDNS name>:<port>/, and an [nanokvm.ai_mode]
    .embedded AI Mode is the viewer's own AI tab; otherwise the device's self-signed https on 443 and on
    [nanokvm.ai_mode].port, by tailnet IPv4 address first (KVMs often lack MagicDNS). No miosd: it is no MiOS node."""
    kvm = facts["ssot"].get("nanokvm") or {}
    title = kvm.get("title") or "AI Mode"
    dns = (host["dns_name"] or "").rstrip(".")
    served = bool(kvm.get("viewer_port")) and bool(dns)
    if served:
        viewer = f"https://{dns}:{kvm['viewer_port']}/"
        note = f"{title} is a tab inside the NanoKVM viewer." if kvm.get("embedded") else ""
    else:
        addr = host["address"] or dns or host["name"]
        viewer = "https://" + (f"[{addr}]" if ":" in addr else addr) + "/"
        note = (f"{host['name']} uses a self-signed certificate: the browser asks once to trust it for this address. "
                f"{title} also floats inside the NanoKVM viewer.")
    origin = f"https://{dns}" if served else viewer[:-1]
    ai_web = viewer if kvm.get("embedded") else (f"{origin}:{kvm['port']}/" if kvm.get("port") else "")
    blank = {k: None for k in _TARGET_KEYS}
    targets = ([{**blank, "entry": "nanokvm", "label": title, "transport": "ai-mode", "host": host["name"],
                 "note": note, "web": ai_web}] if ai_web else [])
    targets.append({**blank, "entry": "nanokvm", "label": NANOKVM_VIEWER, "transport": "viewer", "host": host["name"], "note": note,
                    "web": viewer})
    catalogue = {"entries": [{"id": "nanokvm", "label": "NanoKVM", "type": "graphical", "transports": [t["transport"] for t in targets]}],
                 "transports": [{"id": t["transport"], "label": t["label"]} for t in targets]}
    return {"object": DESKTOPS_OBJECT, "host": host["name"], "state": "ok", "detail": "", "catalogue": catalogue,
            "targets": targets, "windows": None}


async def desktop_facts(facts: Json, host_name: str, merged: Json, timeout: float,
                        run: Callable[[list[str], float], Awaitable[tuple[int, bytes]]] = _run) -> Optional[Json]:
    """One host's desktop targets: every graphical and ide [remote.sessions] entry x transport `miosd remote-session
    resolve` offers there (the IDE: its tailnet URL, ssh tunnel and phone command), and `mios-rdp windows-sessions`
    (with each RDP option's .rdp) on a Windows host."""
    hosts = host_index(facts)
    want = host_name.lower()
    host = next((h for h in hosts if want in (h["name"].lower(), h["dns_name"].split(".")[0].lower())), None)
    if host is None:
        return None
    if host.get("role") == "device":
        return nanokvm_desktops(facts, host)
    miosd = _program(merged, _table(merged, "terminal", "sessions").get("program"))
    out: Json = {"object": DESKTOPS_OBJECT, "host": host["name"], "state": "ok", "detail": "", "catalogue": None,
                 "targets": [], "windows": None}
    rc, raw = await run([miosd, "remote-session", "catalogue", "--root", _TREE], timeout) if miosd else (-1, b"")
    try:
        catalogue = json.loads(raw) if rc == 0 else None
    except ValueError:
        catalogue = None
    if isinstance(catalogue, dict):
        out["catalogue"] = _catalogue_view(catalogue)
        me = hosts[0]
        _rc, virt_raw = await run(["systemd-detect-virt"], timeout)
        virt = virt_raw.decode("utf-8", "replace").strip()
        base = [miosd, "remote-session", "resolve", "--root", _TREE, "--host", host["name"], "--host-name", host["name"],
                "--dns-name", host["dns_name"], "--address", host["address"] or (facts["request"]["host"] if host["self"] else "")]
        roles = catalogue_roles(catalogue, host, virt)
        browser_roles = guacamole_target_roles(catalogue, host, roles)
        base += ["--gateway-name", me["name"], "--gateway-dns-name", me["dns_name"]]
        base += [a for r in catalogue_roles(catalogue, me, virt) for a in ("--gateway-role", r)]
        jobs = [base + [a for role in (browser_roles if t == "guacamole-browser" else roles)
                        for a in ("--role", role)] + ["--entry", e["id"], "--transport", t]
                for e in out["catalogue"]["entries"] if e["type"] in ("graphical", "ide") for t in e["transports"]
                if t != "guacamole-browser" or browser_roles]
        bindings = guacamole_bindings(merged) if any(j[-1] == "guacamole-browser" for j in jobs) else set()
        sem = asyncio.Semaphore(6)

        async def one(argv: list[str]) -> tuple[int, bytes]:
            async with sem:
                return await run(argv, timeout)

        for code, body in await asyncio.gather(*(one(j) for j in jobs)):
            try:
                t = json.loads(body) if code == 0 else None
            except ValueError:
                t = None
            host_portal = private_browser_host_portal(t, host, facts) if isinstance(t, dict) else ""
            if isinstance(t, dict) and (host_portal or guacamole_target_available(t, bindings)):
                row = {k: (_text(t[k], 4000) if isinstance(t.get(k), str) else None) for k in _TARGET_KEYS}
                if host_portal:
                    row["browser"] = host_portal
                elif portal_desktop_href(t):
                    row["browser"] = portal_desktop_href(t)
                # A stream's launch_help (how to open a client the page cannot launch) rides in the note.
                help_text = _text(t["help"], 4000) if isinstance(t.get("help"), str) else None
                if help_text:
                    row["note"] = f"{row['note']} {help_text}" if row["note"] else help_text
                out["targets"].append(row)
    else:
        out["detail"] = "the [remote.sessions] catalogue is not available here"
    if host["os"].lower() == "windows" or host["backend"] in _WINDOWS_BACKENDS:
        out["windows"] = await _windows_sessions(host, timeout, run)
    if not out["targets"] and not out["windows"]:
        out["state"] = "unavailable"
    return out


async def _windows_sessions(host: Json, timeout: float, run: Callable[[list[str], float], Awaitable[tuple[int, bytes]]]) -> Optional[Json]:
    """`mios-rdp windows-sessions` for a Windows host, each RDP option with its generated .rdp text."""
    tool = os.path.join(_TREE, "usr", "libexec", "mios", "mios-rdp")
    name = host["dns_name"] or host["name"]
    rc, raw = await run([tool, "windows-sessions", "--host", name], timeout)
    try:
        doc = json.loads(raw) if rc == 0 else None
    except ValueError:
        return None
    if not isinstance(doc, dict) or not isinstance(doc.get("options"), list):
        return None
    keys = ("id", "label", "transport", "address", "uri", "user", "warning")
    options = []
    for o in doc["options"][:_MAX_LIST]:
        if not isinstance(o, dict):
            continue
        row: Json = {k: _text(o.get(k), 2000) for k in keys if isinstance(o.get(k), str)}
        row.update({k: o.get(k) is True for k in ("default", "reconnects", "explicit")})
        row["disconnects"] = _text(o.get("disconnects"), 64) or None
        if row.get("transport") == "rdp" and row.get("id"):
            frc, text = await run([tool, "windows-sessions", "--host", name, "--rdp-file", row["id"]], timeout)
            if frc == 0 and text:
                row["rdp_file"] = text.decode("utf-8", "replace")[:4000]
        options.append(row)
    return {"host": _text(doc.get("host"), 253), "console_user": _text(doc.get("console_user"), 64) or None,
            "probed": doc.get("probed") is True, "options": options}


def home_enabled(merged: Json) -> bool:
    """True when [portal.home] validates and the bundle is on disk: / then serves the Portal."""
    try:
        return home_config(merged) is not None and os.path.isfile(BUNDLE)
    except Exception:  # noqa: BLE001 -- a bad tier never takes / down: the plain list answers
        return False


def _hostname() -> str:
    try:
        with open("/proc/sys/kernel/hostname", encoding="utf-8") as fh:
            return _name(fh.read().strip())
    except OSError:
        return ""


def shell_response(merged: Json, theme_css: str, user: str, plain: str = "") -> HTMLResponse:
    import mios_toml
    home = home_config(merged)
    assert home is not None
    return HTMLResponse(shell_html(theme_css, str(mios_toml.colors().get("bg") or ""), boot_payload(home, user, _hostname(), merged), plain),
                        headers={"Cache-Control": "no-store, must-revalidate"})


def _request_user(request: Any) -> str:
    """Use the signed-in account for display and client launch links, not for authorization."""
    from mios_pipe.routing import portal as _portal
    scope = getattr(request, "scope", None) or {}
    if scope.get("mios_signed_in"):
        user = scope.get("mios_portal_username")
        return user if isinstance(user, str) else ""
    return _portal.PORTAL_USER


async def home_page(request: Request) -> Response:
    """GET / and /configure: the Portal while [portal.home] validates and its bundle exists, else a plain list of the services."""
    from mios_pipe.routing import portal as _portal, portal_proxy
    if not _portal._portal_authed(request):
        return RedirectResponse("/login", status_code=303)
    merged = _merged()
    public = str(_table(merged, "portal").get("public_host") or "")
    plain = plain_list([{"name": s["name"], "url": portal_proxy.resolve_public_url(request, s, _portal.PORTAL_PUBLIC_HOST, public)}
                        for s in _portal._PORTAL_SERVICES])
    if home_enabled(merged):
        return shell_response(merged, _portal._portal_theme_css(), _request_user(request), plain)
    return HTMLResponse('<!DOCTYPE html>\n<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">'
                        f"<title>MiOS</title></head><body>{plain}</body></html>", headers={"Cache-Control": "no-store, must-revalidate"})


STATS_OBJECT = "mios.portal.home.stats"
_STATS_KEYS = ("host", "os", "kernel", "uptime_s", "cpu", "cpu_ticks", "load", "mem_used_pct", "mem_total_gb", "swap_used_pct",
               "net_bytes", "disk_bytes")
_LABELS = re.compile(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)*")


def quick_stats(facts: Json) -> Json:
    """This machine at a glance, for the Overview of any Portal of the mesh: the host counters of the cached facts, the
    root file system's use, how many services failed, containers running of all, and desktop sessions ready. Counts only:
    no service, account, address or container name."""
    p = facts["probes"]
    host = p.get("host") or {}
    root = next((v for v in p.get("volumes") or [] if isinstance(v, dict) and v.get("mount") == "/"), None)
    boxes, failed = p.get("containers"), p.get("failed_units")
    systems = (p.get("sessions") or {}).get("systems") or []
    return {"object": STATS_OBJECT, "ts": facts["ts"], **{k: host[k] for k in _STATS_KEYS if k in host},
            "disk_pct": root.get("used_pct") if root else None,
            "failed": len(failed) if isinstance(failed, list) else None,
            "containers": [sum(1 for c in boxes if isinstance(c, dict) and c.get("state") == "running"), len(boxes)]
            if isinstance(boxes, list) else None,
            "desktops": sum(1 for x in systems if isinstance(x, dict) and x.get("ready") is True)}


def mesh_suffixes(host_header: str) -> set[str]:
    """Whose pages may read GET /portal/home/stats with the person's session: this tailnet's MagicDNS suffix (the cached
    `tailscale status`, else the *.ts.net name this request was served under) and the Portal's public host."""
    from mios_pipe.routing import portal as _portal
    hit = _CACHE.get("facts")
    tailnet = (hit[2].get("tailnet") or {}) if hit else {}
    out = {str(tailnet.get("suffix") or "").strip(".").lower()}
    own = re.sub(r":\d+$", "", host_header or "").strip("[]").rstrip(".").lower()
    if own.endswith(".ts.net") and own.count(".") >= 3:
        out.add(own.split(".", 1)[1])
    public = str((hit[1].get("public_host") if hit else "") or _portal.PORTAL_PUBLIC_HOST or "").strip(".").lower()
    return {x for x in out | {"=" + public} if x.count(".") >= 1 and _LABELS.fullmatch(x.lstrip("="))}


def origin_allowed(origin: str, host_header: str) -> bool:
    """An https page of a machine of this tailnet (https://<name>.<MagicDNS suffix>[:port]) or of the public host; never
    http, a path, a user or another site."""
    from urllib.parse import urlsplit
    try:
        u = urlsplit(origin or "")
        name = (u.hostname or "").lower()
        u.port      # noqa: B018 -- a port that is no number raises
    except ValueError:
        return False
    if u.scheme != "https" or u.username or u.password or u.path or u.query or u.fragment or not _LABELS.fullmatch(name):
        return False
    for suffix in mesh_suffixes(host_header):
        if suffix.startswith("=") and name == suffix[1:]:
            return True
        if not suffix.startswith("=") and name.endswith("." + suffix) and name != suffix:
            return True
    return False


def portal_origins(ssot: Json, tailnet: Json) -> list[str]:
    """The https origins of the mesh's own Portals, which may show this machine's desktop on top of their page: the names
    of the Tailscale Services that carry the portal route (also one only other machines serve), and each machine with a [tailscale.services].host_tags tag.
    Never a wildcard: a phone, a guest or an untagged device of the tailnet is not in it. [] when the tailnet is unknown."""
    suffix = str(tailnet.get("suffix") or "").strip(".").lower()
    if suffix.count(".") < 2 or not suffix.endswith(".ts.net") or not _LABELS.fullmatch(suffix):
        return []
    names = {f"{label}.{suffix}" for label, s in ssot["services"]["items"].items() if "portal" in s["routes"]}
    tags = set(ssot["host_tags"])
    for host in [tailnet.get("self") or {}, *(tailnet.get("peers") or [])]:
        dns = str(host.get("dns_name") or "").rstrip(".").lower()
        if tags & set(host.get("tags") or []) and dns.endswith("." + suffix):
            names.add(dns)
    return sorted("https://" + n for n in names if _LABELS.fullmatch(n))


async def desktop_place(merged: Json) -> tuple[set[str], list[str]]:
    """(this machine's names, portal_origins) for /portal/desktop?own=1, from the cached facts; asked for once when there
    are none yet. No answer is no origin: the page is then shown by this Portal alone."""
    import socket
    hit = _CACHE.get("facts")
    if not hit or not (hit[2].get("tailnet") or {}).get("suffix"):
        try:
            await collect_facts("", "https", "", [], merged)
        except Exception:  # noqa: BLE001 -- the desktop still opens on its own Portal
            log.warning("portal desktop: no mesh facts", exc_info=True)
        hit = _CACHE.get("facts")
    tailnet = (hit[2].get("tailnet") or {}) if hit else {}
    me = tailnet.get("self") or {}
    names = {str(_table(merged, "guacamole").get("self_name") or ""), str(me.get("name") or ""),
             str(me.get("dns_name") or "").split(".")[0], socket.gethostname().split(".")[0]}
    return {n.lower() for n in names if n}, portal_origins(hit[1], tailnet) if hit else []


def cors_headers(origin: str) -> dict[str, str]:
    """What lets an allowed page read the answer with the person's session (origin_allowed decides; never "*")."""
    return {"Access-Control-Allow-Origin": origin, "Access-Control-Allow-Credentials": "true", "Vary": "Origin"}


def _request_origin(request: Request) -> tuple[str, str]:
    from mios_pipe.routing import portal_proxy
    host = portal_proxy._strip_host_port(str(request.headers.get("x-forwarded-host", "")).split(",")[0].strip()
                                         or str(request.headers.get("host", "")))
    return host.strip("[]"), portal_proxy._request_scheme(request)


home_router = APIRouter()


@home_router.get("/portal/home.json")
async def portal_home_facts(request: Request) -> JSONResponse:
    """The Portal home facts: whitelisted SSOT projection + live probes (auth-gated)."""
    from mios_pipe.routing import portal as _portal
    if not _portal._portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)
    host, scheme = _request_origin(request)
    facts = await collect_facts(host, scheme, _request_user(request),
                                [int(s["port"]) for s in _portal._PORTAL_SERVICES])
    if facts is None:
        return JSONResponse({"error": "[portal.home] is disabled or invalid"}, status_code=404)
    return JSONResponse(facts, headers={"Cache-Control": "no-store"})


@home_router.get("/portal/home/desktops")
async def portal_home_desktops(request: Request, host: str = "") -> JSONResponse:
    """One host's desktop launch targets, resolved on demand and cached for [portal.home].desktops_cache_s."""
    from mios_pipe.routing import portal as _portal
    if not _portal._portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)
    merged = _merged()
    home = home_config(merged)
    if home is None or not _name(host):
        return JSONResponse({"error": "unknown host"}, status_code=404)
    key, now = "desktops:" + host.lower(), time.time()
    hit = _CACHE.get(key)
    if hit and now - hit[0] < home["desktops_cache_s"]:
        return JSONResponse(hit[1], headers={"Cache-Control": "no-store"})
    origin, scheme = _request_origin(request)
    facts = await collect_facts(origin, scheme, _portal.PORTAL_USER, [], merged=merged)
    out = await desktop_facts(facts, host, merged, home["probe_timeout_s"]) if facts else None
    if out is None:
        return JSONResponse({"error": "unknown host"}, status_code=404)
    _CACHE[key] = (now, out)
    return JSONResponse(out, headers={"Cache-Control": "no-store"})


def _mesh_cors(request: Request) -> dict[str, str]:
    origin = str(request.headers.get("origin") or "")
    return cors_headers(origin) if origin and origin_allowed(origin, str(request.headers.get("host") or "")) else {}


@home_router.options("/portal/home/stats")
async def portal_home_stats_preflight(request: Request) -> Response:
    """The browser's preflight from another Portal of the mesh: allowed (204 + CORS) or refused (403, no CORS)."""
    cors = _mesh_cors(request)
    if not cors:
        return Response(status_code=403, headers={"Vary": "Origin"})
    return Response(status_code=204, headers={**cors, "Access-Control-Allow-Methods": "GET",
                                              "Access-Control-Max-Age": str(mesh_limits(_merged())[0])})


@home_router.get("/portal/home/stats")
async def portal_home_stats(request: Request) -> JSONResponse:
    """This machine's quick stats (quick_stats) for the Overview of every Portal of the mesh, from the facts cache;
    readable cross-origin only by an origin_allowed page, with the person's session on this machine (else 401)."""
    from mios_pipe.routing import portal as _portal
    headers = {"Cache-Control": "no-store", "Vary": "Origin", **_mesh_cors(request)}
    if not _portal._portal_authed(request):
        return JSONResponse({"error": "sign in to the MiOS Portal first", "signin": True}, status_code=401, headers=headers)
    host, scheme = _request_origin(request)
    facts = await collect_facts(host, scheme, _request_user(request), [])
    if facts is None:
        return JSONResponse({"error": "[portal.home] is disabled or invalid"}, status_code=404, headers=headers)
    return JSONResponse(quick_stats(facts), headers=headers)


@home_router.get("/portal/home/wallpaper")
async def portal_home_wallpaper(request: Request) -> Response:
    """Serve only the baked wallpaper renderer, in a sandbox behind the existing Portal session gate."""
    from mios_pipe.routing import portal as _portal
    if not _portal._portal_authed(request):
        return Response("auth required", status_code=401, media_type="text/plain")
    try:
        with open(WALLPAPER, "rb") as fh:
            body = fh.read(_MAX_OUT + 1)
    except OSError:
        return Response(status_code=404)
    if not body or len(body) > _MAX_OUT:
        return Response(status_code=404)
    return Response(body, media_type="text/html", headers={
        "Cache-Control": "private, no-store",
        "Content-Security-Policy": "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; "
                                   "frame-ancestors 'self'; sandbox allow-scripts; base-uri 'none'; form-action 'none'",
        "Referrer-Policy": "no-referrer",
        "X-Content-Type-Options": "nosniff",
    })


@home_router.get("/portal/home.js")
async def portal_home_js(request: Request) -> Response:
    """The bundle built from usr/lib/mios/ts/portal (ETag-revalidated)."""
    from mios_pipe.routing import portal as _portal
    if not _portal._portal_authed(request):
        return Response("auth required", status_code=401, media_type="text/plain")
    try:
        with open(BUNDLE, "rb") as fh:
            body = fh.read()
    except OSError:
        return Response("bundle missing", status_code=404, media_type="text/plain")
    tag = '"' + hashlib.sha256(body).hexdigest()[:32] + '"'
    if request.headers.get("if-none-match") == tag:
        return Response(status_code=304, headers={"ETag": tag})
    return Response(body, media_type="application/javascript", headers={"ETag": tag, "Cache-Control": "no-cache"})


@home_router.get("/portal/classic")
async def portal_classic(request: Request) -> Response:
    """The old dashboard's address leads to the Portal."""
    from mios_pipe.routing import portal as _portal
    return RedirectResponse("/" if _portal._portal_authed(request) else "/login", status_code=303)
