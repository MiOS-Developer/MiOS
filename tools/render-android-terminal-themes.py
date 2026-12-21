#!/usr/bin/env python3
# AI-hint: Export both Android Terminal color themes from MiOS's vendor palette.
# AI-related: usr/share/mios/mios.toml, usr/lib/mios/mios_toml.py, tests/test-android-terminal-themes.py
"""Generate the Alacritty color subset consumed by Android's Terminal app."""

import argparse
import json
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_toml  # noqa: E402

ANSI = ("black", "red", "green", "yellow", "blue", "magenta", "cyan", "white")


def render(data, mode):
    """Resolve a variant against the original colors, independent of the active desktop mode."""
    if mode not in ("light", "dark"):
        raise ValueError("expected a light or dark theme")
    base = mios_toml.section(data, "colors")
    variant = mios_toml.section(data, "theme.palette." + mode)
    if not variant:
        raise ValueError(f"missing [theme.palette.{mode}]")
    name = mios_toml.section(data, "theme.terminal").get("scheme_name")
    if not isinstance(name, str) or not name.strip() or not name.isprintable():
        raise ValueError("missing or invalid [theme.terminal].scheme_name")

    def color(key):
        value = variant.get(key, base.get(key))
        if isinstance(value, str) and value.startswith("colors."):
            value = base.get(value.removeprefix("colors."))
        if not isinstance(value, str) or not re.fullmatch(r"#[0-9a-fA-F]{6}", value):
            raise ValueError(f"{mode} theme needs a valid #RRGGBB value for {key}")
        return value

    bg, fg = color("bg"), color("fg")
    if bg.casefold() == fg.casefold():
        raise ValueError(f"{mode} theme has identical foreground and background")

    def ink(surface):
        return fg if mios_toml.is_dark_colour(surface) == mios_toml.is_dark_colour(bg) else bg

    # The selection uses the same role as the MiOS Windows Terminal profile.
    cursor, selection = color("cursor"), color("muted")
    sections = {
        "primary": {"background": bg, "foreground": fg},
        "normal": {key: color(f"ansi_{i}_{key}") for i, key in enumerate(ANSI)},
        "bright": {key: color(f"ansi_{i + 8}_bright_{key}") for i, key in enumerate(ANSI)},
        "cursor": {"cursor": cursor, "text": ink(cursor)},
        "selection": {"background": selection, "text": ink(selection)},
    }
    lines = ["name = " + json.dumps(f"{name} {mode.title()}", ensure_ascii=False)]
    for section, fields in sections.items():
        lines.extend(("", f"[colors.{section}]"))
        lines.extend(f'{key} = "{value}"' for key, value in fields.items())
    return "\n".join(lines) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True, help="Directory for MiOS-Dark.toml and MiOS-Light.toml")
    parser.add_argument("--check", action="store_true", help="Compare existing imports without writing files")
    args = parser.parse_args(argv)
    try:
        data = mios_toml.vendor_tree(str(ROOT))
        # Validate both variants before publishing either.
        files = {args.out / f"MiOS-{mode.title()}.toml": render(data, mode) for mode in ("dark", "light")}
        for path, text in files.items():
            if args.check:
                if path.read_bytes() != text.encode("utf-8"):
                    raise ValueError(f"{path} differs from the current MiOS palette")
            else:
                mios_toml.write_atomic(str(path), text)
            print(path)
    except (OSError, ValueError) as exc:
        print(f"Android Terminal theme export failed: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
