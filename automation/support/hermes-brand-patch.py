#!/usr/bin/env python3
# AI-hint: Patch script that makes Hermes' fixed upstream branding (the banner frame title, the credit after the model name, the compact banner, the ⚕ status-bar and working marks, the upstream logo line) read the active skin's branding, which the mios skin projects from mios.toml; idempotent, and each edit is skipped when upstream moves its anchor.
# AI-related: automation/72-hermes-agent.sh, /usr/libexec/mios/mios-hermes-surface.py, hermes_cli/banner.py, cli.py, usr/libexec/mios/test_mios_hermes_surface.py
# AI-functions: patch, main
"""Route Hermes' fixed branding through the active skin.

The helpers land at the end of hermes_cli/banner.py; cli.py reaches them through
an import expression, because its module body ends by running the CLI. A skin
without the keys keeps upstream's text, so only the mios skin changes anything.
Usage: hermes-brand-patch.py <hermes-agent source tree>
"""
from __future__ import annotations

import sys
from pathlib import Path

MARKER = "MIOS-PATCH: brand"
UPSTREAM = "Nous Research"
MARK = "⚕"   # upstream's status-bar and working mark
HELPERS = '''

def _mios_brand(key, fallback):  # MIOS-PATCH: brand
    """The active skin's branding[key], "" included; upstream's text when the skin has no such key."""
    try:
        from hermes_cli.skin_engine import get_active_skin
        branding = get_active_skin().branding or {}
    except Exception:
        return fallback
    value = branding.get(key)
    return fallback if value is None else str(value)


def _mios_credit(separator):  # MIOS-PATCH: brand
    """The credit after the model name, with its separator; nothing when the skin's credit is empty."""
    credit = _mios_brand("credit", "''' + UPSTREAM + '''")
    return f"{separator}{credit}[/]" if credit else ""


def _mios_mark():  # MIOS-PATCH: brand
    """The status-bar mark and its space; nothing when the skin's status_mark is empty."""
    mark = _mios_brand("status_mark", "''' + MARK + '''")
    return f"{mark} " if mark else ""
'''
B = "__import__('hermes_cli.banner', fromlist=['_mios_brand'])"
# (file, upstream literal, replacement). Every literal is replaced wherever it occurs.
EDITS = (
    ("hermes_cli/banner.py", 'base = f"Hermes Agent v{VERSION} ({RELEASE_DATE})"',
     'base = _mios_brand("title", f"Hermes Agent v{VERSION} ({RELEASE_DATE})")'),
    ("hermes_cli/banner.py", " [dim {dim}]·[/] [dim {dim}]" + UPSTREAM + "[/]",
     "{_mios_credit(f' [dim {dim}]·[/] [dim {dim}]')}"),
    ("hermes_cli/banner.py", "        console.print(_logo)\n        console.print()\n",
     "        if str(_logo).strip():  # MIOS-PATCH: brand -- a blank skin logo prints no line\n"
     "            console.print(_logo)\n            console.print()\n"),
    ("cli.py", ' [dim {dim_color}]- ' + UPSTREAM + '[/]',
     '{' + B + "._mios_credit(f' [dim {dim_color}]- ')}"),
    ("cli.py", 'version_line = f"Hermes Agent v{_version} ({_release_date})"',
     'version_line = ' + B + '._mios_brand("title", f"Hermes Agent v{_version} ({_release_date})")'),
    ("cli.py", f'line1 = "{MARK} NOUS HERMES - AI Agent Framework"',
     f'line1 = {B}._mios_brand("compact_title", "{MARK} NOUS HERMES - AI Agent Framework")'),
    ("cli.py", f'tiny_line = "{MARK} NOUS HERMES"',
     f'tiny_line = {B}._mios_brand("compact_tiny", "{MARK} NOUS HERMES")'),
    ("cli.py", f'f"{{battery_prefix}}{MARK} {{snapshot', 'f"{battery_prefix}{' + B + '._mios_mark()}{snapshot'),
    ("cli.py", f'f"{MARK} {{snapshot', 'f"{' + B + '._mios_mark()}{snapshot'),
    ("cli.py", f'f"{MARK} {{self.model', 'f"{' + B + '._mios_mark()}{self.model'),
    ("cli.py", f'("class:status-bar", " {MARK} ")', '("class:status-bar", " " + ' + B + '._mios_mark())'),
    ("cli.py", f'_state_fragment("class:prompt-working", "{MARK}")',
     f'_state_fragment("class:prompt-working", {B}._mios_brand("working_mark", "{MARK}"))'),
    ("cli.py", f'label = " {MARK} Hermes "',
     f'label = {B}._mios_brand("response_label", " {MARK} Hermes ")'),
)


def patch(root: Path) -> int:
    sources = {}
    for rel in sorted({rel for rel, _, _ in EDITS}):
        try:
            sources[rel] = (root / rel).read_text(encoding="utf-8")
        except OSError as error:
            print(f"[brand-patch] cannot read {root / rel}: {error}")
            return 1
    if MARKER in sources["hermes_cli/banner.py"]:
        print(f"[brand-patch] already patched: {root}")
        return 0
    for rel, old, new in EDITS:
        count = sources[rel].count(old)
        if not count:
            print(f"[brand-patch] anchor not found (upstream drift?) -- SKIPPED: {rel}: {old[:60]!a}")
            continue
        sources[rel] = sources[rel].replace(old, new)
    sources["hermes_cli/banner.py"] = sources["hermes_cli/banner.py"].rstrip("\n") + "\n" + HELPERS
    for rel, src in sources.items():
        (root / rel).write_text(src, encoding="utf-8")
        print(f"[brand-patch] patched {root / rel}")
    return 0


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: hermes-brand-patch.py <hermes-agent source tree>")
        return 2
    return patch(Path(sys.argv[1]))


if __name__ == "__main__":
    sys.exit(main())
