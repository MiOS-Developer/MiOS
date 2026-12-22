# AI-hint: Reference tooling (never applied by the build): plans a capped, aspect-matched, even-sized private desktop mode from a measured phone CSS viewport and device pixel ratio, budgeted by orientation and a pixel ceiling, at 15 Hz.
# AI-related: tools/patches/portal/private_output_apply.py, tools/patches/portal/test_phone_mode.py
# AI-doc: tools/patches/portal/README.md
"""Plan a capped phone-shaped private desktop mode from a measured CSS viewport."""
import argparse
import math


def phone_mode(width, height, dpr):
    if type(width) is not int or type(height) is not int:
        raise ValueError("viewport must be integer CSS pixels")
    if not (240 <= width <= 2048 and 240 <= height <= 2048):
        raise ValueError("viewport outside supported range")
    if type(dpr) not in (int, float) or not math.isfinite(dpr) or not 1 <= dpr <= 4:
        raise ValueError("unsupported device pixel ratio")
    # Budget by orientation, not by independently clamping each dimension.
    max_width, max_height = (840, 1818) if width <= height else (1818, 840)
    scale = min(dpr, max_width / width, max_height / height,
                math.sqrt(700_000 / (width * height)))
    # Even widths and heights avoid encoder/compositor alignment variance.
    return 2 * int(width * scale / 2), 2 * int(height * scale / 2), 15


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("width", type=int)
    cli.add_argument("height", type=int)
    cli.add_argument("dpr", type=float)
    args = cli.parse_args()
    try:
        width, height, rate = phone_mode(args.width, args.height, args.dpr)
    except ValueError as exc:
        cli.error(str(exc))
    print(f"{width}x{height}@{rate}")


if __name__ == "__main__":
    main()
