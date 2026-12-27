# AI-hint: Shared Tmux-OS design tokens for every MiOS TUI (monitor, agent views, launcher, selectors, dashboards): adaptive title bars, powerline separators, rounded borders, focus cues, review dots, spacing and ASCII fallbacks. Pure stdlib; colours come from mios_toml.colors().
# AI-related: /usr/libexec/mios/mios-mon.py, /usr/lib/mios/mios_agent_tui.py, /usr/share/mios/tmux/mios-theme.tmux.conf, /usr/libexec/mios/mios-sysmon-line
# AI-functions: mode, glyphs, title_bar, selector, panel_kwargs, review_dot, focus_border, tokens, snapshot
#
# Consumers: `import mios_tui_design as ds`. The workspace system-monitor strip (mios-sysmon-line, lane-3821)
# should consume ds.glyphs(mode) for separators and ds.tokens() for colours; `python3 mios_tui_design.py --snapshot`
# prints the resize/theme snapshot used as evidence for the TUI family.
#
# Surfaces: Linux (tmux/ttyd/console), WSL (Windows Terminal, Nerd Font optional), Windows (conhost/pwsh: ASCII).
import os
import sys
import unicodedata

# mode -> glyph set. "nerd" = powerline + rounded; "unicode" = rounded box only; "ascii" = 7-bit (console, TERM=linux/dumb, NO_UNICODE).
_GLYPHS = {
    "nerd":    {"sep_r": "", "sep_l": "", "round_r": "", "round_l": "", "dot_on": "●", "dot_off": "○", "dot_warn": "◐", "focus": "▌", "ell": "…", "box": "ROUNDED"},
    "unicode": {"sep_r": "›", "sep_l": "‹", "round_r": "", "round_l": "", "dot_on": "●", "dot_off": "○", "dot_warn": "◐", "focus": "▌", "ell": "…", "box": "ROUNDED"},
    "ascii":   {"sep_r": ">", "sep_l": "<", "round_r": "", "round_l": "", "dot_on": "*", "dot_off": "o", "dot_warn": "~", "focus": "|", "ell": "~", "box": "ASCII"},
}
# Focus/spacing/contrast tokens shared by all surfaces (cells, not pixels).
SPACING = {"pad_x": 1, "pad_y": 0, "gap": 1, "title_min": 12, "narrow_cols": 80, "compact_cols": 50}


def mode(env=None):
    """MIOS_TUI_GLYPHS=nerd|unicode|ascii wins; else MIOS_ASCII=1/NO_UNICODE/dumb/linux console -> ascii; non-UTF-8 -> ascii;
    MIOS_NERD_FONT=1 (or Windows Terminal/WSL with it set) -> nerd; default unicode (safe without a patched font)."""
    e = os.environ if env is None else env
    forced = (e.get("MIOS_TUI_GLYPHS") or "").lower()
    if forced in _GLYPHS:
        return forced
    if e.get("MIOS_ASCII") == "1" or e.get("NO_UNICODE") or e.get("TERM") in ("linux", "dumb", "vt100", "vt220"):
        return "ascii"
    loc = (e.get("LC_ALL") or e.get("LC_CTYPE") or e.get("LANG") or "").upper()
    if loc and "UTF" not in loc:
        return "ascii"
    if e.get("MIOS_NERD_FONT") == "1" or e.get("MIOS_NERD_FONT_OK") == "1":
        return "nerd"
    return "unicode"


def glyphs(m=None):
    return _GLYPHS[m or mode()]


def width(s):
    return sum(0 if unicodedata.combining(c) or unicodedata.category(c) in ("Cf", "Mn") else 2 if unicodedata.east_asian_width(c) in "WF" else 1 for c in s)


def _clip(s, n, ell, pad=False):
    n, s, ell = max(0, int(n)), "".join(c for c in str(s) if unicodedata.category(c) != "Cc"), "".join(c for c in str(ell) if unicodedata.category(c) != "Cc")
    used, ell_width = width(s), width(ell); room = max(0, n - ell_width) if used > n else n
    out = ""
    for c in s:
        if width(out) + width(c) > room:
            break
        out += c
    out += ell if used > n and ell_width <= n else ""
    return out + " " * max(0, n - width(out)) if pad else out


_SCHEME_DEFAULTS = {
    "dark": {"bg": "#363450", "fg": "#E7DFD3", "accent": "#82B2A3", "subtle": "#A6A1A5", "muted": "#948E8E",
             "ok": "#82B2A3", "success": "#82B2A3", "warn": "#E0C080", "warning": "#E0C080", "err": "#D0707A", "error": "#D0707A", "panel": "#425780"},
    "light": {"bg": "#E0E0E0", "fg": "#282262", "accent": "#39687B", "subtle": "#6B656D", "muted": "#734F39",
              "ok": "#3E6357", "success": "#3E6357", "warn": "#795038", "warning": "#795038", "err": "#8F4650", "error": "#8F4650", "panel": "#D4D4D8"},
}


def tokens(palette=None, scheme=None, data=None):
    """Colour tokens: shared light/dark SSOT palette (accent=focused border/title, subtle/muted=idle, ok/warn/err=status)."""
    resolved = (scheme if scheme in ("light", "dark") else palette["scheme"] if isinstance(palette, dict) and palette.get("scheme") in ("light", "dark")
                else "light" if palette is None and (os.environ.get("MIOS_THEME_MODE") or "").lower() == "light" else "dark")
    defaults, cfg, base = _SCHEME_DEFAULTS[resolved], data, dict(palette) if palette is not None else {}
    if palette is None or (cfg is None and scheme in ("light", "dark")):
        try:
            from mios_toml import colors, load_merged
            cfg = load_merged() if cfg is None else cfg
            if palette is None:
                base = dict(colors(data=cfg))
        except Exception:
            cfg = cfg or {}
    overrides = ((cfg.get("theme") or {}).get("palette") or {}).get(resolved) if isinstance(cfg, dict) and (palette is None or scheme in ("light", "dark")) else None
    if isinstance(overrides, dict):
        base.update({k: v for k, v in overrides.items() if isinstance(v, str) and not v.startswith("colors.")})
        base.update({k: base[v[7:]] for k, v in overrides.items() if isinstance(v, str) and v.startswith("colors.") and v[7:] in base})
        if resolved == "light":
            for role, ansi in (("success", "ansi_2_green"), ("warning", "ansi_3_yellow"), ("error", "ansi_1_red"), ("subtle", "ansi_8_bright_black")):
                if role not in overrides and ansi in base:
                    base[role] = base[ansi]
            if "panel" not in overrides and "canvas" in base:
                base["panel"] = base["canvas"]
    g = base.get
    ok, warn, err = g("ok") or g("success") or defaults["ok"], g("warn") or g("warning") or defaults["warn"], g("err") or g("error") or defaults["err"]
    return {"bg": g("bg", defaults["bg"]), "fg": g("fg", defaults["fg"]), "accent": g("accent", defaults["accent"]),
            "subtle": g("subtle", defaults["subtle"]), "muted": g("muted") or g("subtle") or defaults["muted"],
            "ok": ok, "success": g("success", ok), "warn": warn, "warning": g("warning", warn), "err": err, "error": g("error", err),
            "panel": g("panel", g("surface", defaults["panel"])), "scheme": resolved}


def review_dot(state, m=None):
    """state: ok|pending|warn|fail|none -> (glyph, token). Text fallback keeps meaning without colour (ascii: *, ~, !, o)."""
    gl = glyphs(m)
    return {"ok": (gl["dot_on"], "ok"), "pending": (gl["dot_off"], "subtle"), "warn": (gl["dot_warn"], "warn"),
            "fail": ("!" if (m or mode()) == "ascii" else gl["dot_on"], "err")}.get(state, (gl["dot_off"], "subtle"))


def title_bar(title, cols, focused=False, right="", dot=None, m=None):
    """One-line adaptive title bar, plain text (no markup). Narrow (<80) drops `right`, compact (<50) drops separators."""
    m = m or mode()
    gl = glyphs(m)
    cols = max(1, int(cols))
    lead = gl["focus"] if focused else " "
    d = (review_dot(dot, m)[0] + " ") if dot else ""
    if cols < SPACING["compact_cols"]:
        return _clip(lead if cols == 1 and focused else f"{lead}{d}{title}", cols, gl["ell"], True)
    left = f"{lead}{d}{_clip(title, width(title), '')} {gl['sep_r']}"
    if right and cols >= SPACING["narrow_cols"]:
        r = f"{gl['sep_l']} {_clip(right, width(right), '')} "
        room = cols - width(left) - 1
        if room >= width(r):
            return (left + " " * (cols - width(left) - width(r)) + r)
    return _clip(left, cols, gl["ell"], True)


def focus_border(focused, palette=None):
    """Border colour for a rounded box: accent when focused, subtle otherwise (contrast-checked pair against bg)."""
    t = tokens(palette)
    return t["accent"] if focused else t["subtle"]


def panel_kwargs(focused=False, m=None, palette=None):
    """Rich Panel kwargs: rounded (ASCII in ascii mode) box, focus-aware border, shared padding."""
    from rich import box
    return {"box": getattr(box, glyphs(m)["box"]), "border_style": focus_border(focused, palette),
            "padding": (SPACING["pad_y"], SPACING["pad_x"])}


def snapshot(sizes=((120, 4), (80, 4), (48, 4)), modes=("nerd", "unicode", "ascii")):
    lines = []
    for m in modes:
        for cols, _ in sizes:
            lines.append(f"[{m} {cols}c]")
            lines.append("|" + title_bar("MiOS Monitor", cols, True, "agents 3", "ok", m) + "|")
            lines.append("|" + title_bar("Launcher", cols, False, "", "pending", m) + "|")
            lines.append("|" + title_bar("Selector", cols, False, "review", "warn", m) + "|")
    return "\n".join(lines)


def selector(title, items, cols=None, focus=0, footer="", m=None):
    """Plain-text selector/list block (launcher candidates, pickers): title bar, focus-cued rows, footer hint."""
    m = m or mode()
    cols = cols or int(os.environ.get("COLUMNS") or 0) or 80
    gl = glyphs(m)
    out = [title_bar(title, cols, True, f"{len(items)}", None, m).rstrip()]
    for i, it in enumerate(items):
        out.append(("%s " % gl["focus"] if i == focus else "  ") + _clip(str(it), cols - 2, gl["ell"]))
    if footer:
        out.append(_clip("  " + footer, cols, gl["ell"]))
    return "\n".join(out)


def _cli(argv):
    cols = None
    if "--cols" in argv:
        i = argv.index("--cols"); cols = int(argv[i + 1]); del argv[i:i + 2]
    if argv and argv[0] == "--selector":  # --selector TITLE [FOOTER] < items on stdin
        items = [l.rstrip("\n") for l in sys.stdin if l.strip()]
        print(selector(argv[1], items, cols, 0, argv[2] if len(argv) > 2 else ""))
        return 0
    return None


if __name__ == "__main__":
    if "--selector" in sys.argv:
        sys.exit(_cli(sys.argv[1:]))
    if "--snapshot" in sys.argv:
        print(snapshot())
    else:
        print(mode())
