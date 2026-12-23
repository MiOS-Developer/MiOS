#!/usr/bin/env python3
# AI-hint: Tracked CI wrapper that runs the wallpaper HDR gradient suite living outside tests/test-*.py.
# AI-related: tests/wallpaper/test-hdr-gradient.py, usr/share/mios/wallpaper/shaders/ocean-present-hdr.frag
"""Run tests/wallpaper/test-hdr-gradient.py from the unit-tier registry."""

from __future__ import annotations

import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
SUITE = ROOT / "tests" / "wallpaper" / "test-hdr-gradient.py"


def main() -> int:
    if not SUITE.is_file():
        print(f"missing wallpaper HDR gradient suite: {SUITE}", file=sys.stderr)
        return 1
    completed = subprocess.run([sys.executable, str(SUITE), "-v"], cwd=str(ROOT))
    return completed.returncode


if __name__ == "__main__":
    raise SystemExit(main())
