"""The theme bridge tokens: the resolved dict behind /etc/mios/theme/theme.json and mios-theme.css.

AI-hint: bridge.* tokens for mios-dotfiles-render (registry surfaces theme-bridge-json, theme-bridge-css); the geometry is the
design language of [theme.shell], the twin of mios-gen render.rs design_tokens. Nothing here is a literal: every value is read from the merged SSOT.
AI-related: usr/libexec/mios/mios-dotfiles-render, usr/libexec/mios/mios-sync-theme, usr/share/mios/mios.toml
"""
import json
import os
import subprocess
import sys

import mios_toml

_SEMANTIC = ["bg", "fg", "accent", "cursor", "success", "warning", "error",
             "info", "muted", "subtle", "earth", "silver"]


def _n(v):
    return int(v) if float(v).is_integer() else v


def _keymap_overlay(merged):
    """Super+Escape overlay rows from `mios-gen keymap-overlay`; run as root only the caller's environment may name the generator.

    A row is {keys, label} plus one column per device (keyboard, mouse, touch, touchpad, controller, console: the
    binding text, or "none") and `device`, the column `keys` belongs to. Rows pass through unchanged: the columns
    are the generator's, so the overlay and the compositor binds read the same registry rows."""
    configured = None if os.geteuid() == 0 else merged.get("desktop", {}).get("controls", {}).get("mios_gen")
    gen = os.environ.get("MIOS_GEN") or configured or "/usr/bin/mios-gen"
    if not os.path.isabs(gen):
        print(f"[mios-sync-theme] WARNING: mios_gen {gen!r} is not an absolute path; keymap overlay skipped", file=sys.stderr)
        return []
    try:
        r = subprocess.run([gen, "keymap-overlay", "--from-json", "-"], input=json.dumps(merged, default=str),
                           capture_output=True, text=True, timeout=30)
        if r.returncode == 0:
            rows = json.loads(r.stdout)
            if isinstance(rows, list) and all(isinstance(k, dict) and {"keys", "label"} <= k.keys() for k in rows):
                return rows
        print(f"[mios-sync-theme] WARNING: {gen} keymap-overlay failed (rc={r.returncode}): {r.stderr.strip()[-300:]}", file=sys.stderr)
    except (OSError, ValueError, subprocess.TimeoutExpired) as e:
        print(f"[mios-sync-theme] WARNING: {gen} keymap-overlay: {e}", file=sys.stderr)
    return []


def resolve(merged):
    """The bridge dict (what theme.json serialises)."""
    theme = merged.get("theme", {})
    font = theme.get("font", {})
    pal = mios_toml.colors(merged)
    resolved = {k: pal[k] for k in _SEMANTIC}
    resolved["font_family"] = font.get("family", "GeistMono Nerd Font Mono")
    resolved["font_size"] = font.get("size", 12)
    resolved["acrylic"] = bool(theme.get("acrylic", True))
    resolved["opacity_pct"] = int(theme.get("opacity", 50))
    resolved["shell"] = theme["shell"]
    resolved["search"] = theme["search"]
    resolved["topbar"] = merged["desktop"]["topbar"]
    shell = theme["shell"]
    rad = float(merged["desktop"]["hyprland"]["config"]["decoration"]["rounding"])
    bar, inset, gap = float(shell["top_height_px"]), float(shell["inset_px"]), float(shell["edge_margin_px"])
    power = float(shell["corner_power"])
    if bar < 2 * inset + 2 or not 2.0 <= power <= 10.0:
        raise SystemExit("[mios-sync-theme] theme.shell inset_px / corner_power out of range (design language)")
    resolved["design"] = {
        "bar_px": _n(bar), "inset_px": _n(inset), "gap_px": _n(gap), "control_px": _n(bar - 2 * inset),
        "radius_px": _n(rad), "panel_pad_px": _n(max(inset, rad - bar / 2)),
        "tab_offset_px": _n(rad + min(rad, bar) / 2 + inset), "bar_centre_px": _n(gap + bar / 2),
        "hairline_px": 1, "corner_power": power,
    }

    def ref(v):
        if isinstance(v, str) and v.startswith("design."):
            return resolved["design"][v[len("design."):]]
        if isinstance(v, str) and v.startswith("theme.shell."):
            return shell[v[len("theme.shell."):]]
        return v

    hb = merged["desktop"]["hyprland"].get("hyprbars", {})
    hbc = hb.get("config", {})
    resolved["hyprbars"] = {
        "enabled": bool(hb.get("enabled", False)) and bool(hbc.get("bar_overlay", False)),
        "bar_height": int(ref(hbc.get("bar_height", 0))),
        "bar_padding": int(ref(hbc.get("bar_padding", 0))),
        "bar_button_padding": int(ref(hbc.get("bar_button_padding", 0))),
        "pill_padding": int(ref(hbc.get("pill_padding", 0))),
        "alignment": hbc.get("bar_buttons_alignment", "left"),
        "buttons": [int(ref(b.get("size", 0))) for b in hb.get("buttons", [])],
    }
    resolved["keymap"] = _keymap_overlay(merged)
    actions = merged["keybindings"]["actions"]
    resolved["search_actions"] = [{k: a[k] for k in ("id", "label", "desktop_command")} for a in actions]
    resolved["workspace_count"] = merged["desktop"]["hyprland"]["workspace_count"]
    resolved["launcher"] = merged["desktop"]["hyprland"]["launcher"]
    resolved["terminal_command"] = next(a["desktop_command"] for a in actions if a["id"] == "terminal")
    resolved["agent_poll_ms"] = int(merged["terminal"]["monitor"]["agent_poll_s"] * 1000)
    resolved["radius_px"] = merged["desktop"]["hyprland"]["config"]["decoration"]["rounding"]
    return resolved


def token(tok, merged):
    """Value of @MIOS:bridge.<name>@: bridge.json is the whole dict, the rest are the scalars mios-theme.css reads."""
    r = resolve(merged)
    name = tok[len("bridge."):]
    if name == "json":
        return json.dumps(r, indent=2, sort_keys=True)
    if name == "opacity":
        return str(r["opacity_pct"] / 100)
    if name == "outline_opacity":
        return str(r["shell"]["outline_opacity_pct"] / 100)
    if name == "outline_pct":
        return str(r["shell"]["outline_opacity_pct"])
    if name in ("font_family", "font_size", "radius_px"):
        return str(r[name])
    if name.startswith("design_") and name[len("design_"):] in r["design"]:
        return str(r["design"][name[len("design_"):]])
    raise KeyError(f"token @MIOS:{tok}@ is not a bridge token")
