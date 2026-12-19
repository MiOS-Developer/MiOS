#!/usr/bin/env python3
# AI-hint: Patch script that makes the Hermes banner's credit line come from the active skin's branding.credit (the mios skin carries [mios].developer) instead of upstream's fixed author string; idempotent, and a no-op when upstream moves its anchors.
# AI-related: automation/72-hermes-agent.sh, /usr/libexec/mios/mios-hermes-surface.py, hermes_cli/banner.py, cli.py
# AI-functions: patch, main
from __future__ import annotations

import sys
from pathlib import Path

MARKER = "MIOS-PATCH: banner-credit"
UPSTREAM = "Nous Research"
HELPER = (
    "\n\ndef _mios_credit():  # " + MARKER + "\n"
    "    \"\"\"The active skin's branding.credit; upstream's own line without one.\"\"\"\n"
    "    try:\n"
    "        from hermes_cli.skin_engine import get_active_skin\n"
    "        return (get_active_skin().branding or {}).get(\"credit\") or \"" + UPSTREAM + "\"\n"
    "    except Exception:\n"
    "        return \"" + UPSTREAM + "\"\n"
)
# (file under the Hermes tree, literal, replacement): each literal sits inside an f-string.
EDITS = (
    ("hermes_cli/banner.py", "[dim {dim}]" + UPSTREAM + "[/]", "[dim {dim}]{_mios_credit()}[/]"),
    ("cli.py", "[dim {dim_color}]- " + UPSTREAM + "[/]",
     "[dim {dim_color}]- {__import__('hermes_cli.banner', fromlist=['_mios_credit'])._mios_credit()}[/]"),
)


def patch(root: Path) -> int:
    for rel, old, new in EDITS:
        path = root / rel
        try:
            src = path.read_text(encoding="utf-8")
        except OSError as error:
            print(f"[banner-credit-patch] cannot read {path}: {error}")
            return 1
        if MARKER in src or (rel != "hermes_cli/banner.py" and new in src):
            print(f"[banner-credit-patch] already patched: {path}")
            continue
        if old not in src:
            print(f"[banner-credit-patch] anchor not found (upstream drift?) -- SKIPPED, no change: {path}")
            continue
        src = src.replace(old, new)
        if rel == "hermes_cli/banner.py":
            src = src.rstrip("\n") + HELPER
        path.write_text(src, encoding="utf-8")
        print(f"[banner-credit-patch] patched {path}")
    return 0


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: hermes-banner-credit-patch.py <hermes-agent source tree>")
        return 2
    return patch(Path(sys.argv[1]))


if __name__ == "__main__":
    sys.exit(main())
