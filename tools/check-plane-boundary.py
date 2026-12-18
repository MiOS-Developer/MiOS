#!/usr/bin/env python3
# AI-hint: gate for the Blade/guest plane boundary (task_3162). Every capability an archetype grants has a declared role shape; a guest-plane archetype never grants a Blade-plane capability.
# AI-doc: usr/share/mios/mios.toml [blade.role_shapes] [blade.capability_shapes] [blade.plane_boundary]
"""Usage: check-plane-boundary.py [path/to/mios.toml]. Exit 0 clean, 1 on violations."""
import os
import sys
import tomllib


def violations(doc):
    blade = doc.get("blade", {})
    arch = blade.get("archetypes", {})
    shapes = blade.get("role_shapes", {})
    caps = blade.get("capability_shapes", {})
    guests = blade.get("plane_boundary", {}).get("guest_archetypes", [])
    out = []
    granted = {c for g in arch.values() for c in g}
    for cap in sorted(granted - set(caps)):
        out.append(f"capability {cap} is granted but has no shape in [blade.capability_shapes]")
    for cap in sorted(set(caps) - granted):
        out.append(f"capability {cap} has a shape but no archetype grants it (retire the entry)")
    for cap, shape in sorted(caps.items()):
        if shape not in shapes or shapes[shape].get("plane") not in ("blade", "guest"):
            out.append(f"capability {cap} has shape {shape!r} with no plane in [blade.role_shapes]")
    for g in guests:
        if g not in arch:
            out.append(f"guest archetype {g} is not a key of [blade.archetypes]")
            continue
        for cap in arch[g]:
            if shapes.get(caps.get(cap), {}).get("plane") == "blade":
                out.append(f"guest-plane archetype {g} claims Blade-plane capability {cap} "
                           f"(shape {caps[cap]})")
    return out


def main(argv):
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    path = argv[1] if len(argv) > 1 else os.path.join(root, "usr/share/mios/mios.toml")
    with open(path, "rb") as f:
        found = violations(tomllib.load(f))
    for v in found:
        print("VIOLATION:", v)
    if not found:
        print("plane boundary: ok")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
