#!/usr/bin/env python3
# AI-hint: gate for the Blade/guest plane boundary (task_3162). Every capability an archetype grants has a declared role shape; a guest-plane archetype never grants a Blade-plane capability.
# AI-doc: usr/share/mios/mios.toml [blade.role_shapes] [blade.capability_shapes] [blade.plane_boundary] [blade.hardware_roles]
"""Usage: check-plane-boundary.py [path/to/mios.toml]. Exit 0 clean, 1 on violations."""
import glob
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


def hardware_role_violations(doc, root):
    """[blade.hardware_roles] (task 3839): off on the default node kind, gated on the unit, never a guest's."""
    blade = doc.get("blade", {})
    roles, shapes, kind = blade.get("hardware_roles", {}), blade.get("shapes", {}), blade.get("node_kind")
    marker = blade.get("bare_metal_marker")
    # Both must stand on a hardware-role unit: the marker role-apply writes, and systemd's own check.
    conditions = (f"ConditionPathExists={marker}", "ConditionVirtualization=no")
    out = []
    if roles and not (isinstance(marker, str) and marker.startswith("/")):
        out.append(f"[blade].bare_metal_marker {marker!r} is not an absolute path")
    if kind not in blade.get("node_kinds", {}):
        out.append(f"[blade].node_kind {kind!r} is not a key of [blade.node_kinds]")
    for unit, role in sorted(roles.items()):
        shape = next((n for n, s in shapes.items() if isinstance(s, dict) and role in s.get("roles", [])), None)
        if shape is None:
            out.append(f"hardware role {role} ({unit}) is in no [blade.shapes] roles list")
        elif kind in shapes[shape].get("hosts", []):
            out.append(f"hardware role {role} ({unit}) is open to the default node kind {kind}: "
                       f"[blade].node_kind must default to a kind that hosts no hardware role")
        elif unit not in blade.get("shape_services", {}).get(shape, []):
            out.append(f"hardware-role unit {unit} is not in [blade.shape_services].{shape}")
        files = [p for pat in (f"usr/lib/systemd/*/{unit}.service", f"usr/share/containers/systemd/**/{unit}.container")
                 for p in glob.glob(os.path.join(root, pat), recursive=True)]
        if files or f"{unit}.service" in doc.get("units", {}):
            files += glob.glob(os.path.join(root, f"usr/lib/systemd/system/{unit}.service.d/*.conf"))
            lines = {line.strip() for p in files for line in open(p, encoding="utf-8", errors="replace")}
            for cond in conditions:
                if cond not in lines:
                    out.append(f"hardware-role unit {unit} (role {role}) lacks {cond}: it could start on a hosted node")
    needs = {u: [c] if isinstance(c, str) else list(c) for t in ("requires", "any_of")
             for u, c in blade.get(t, {}).items() if u in roles}
    for guest in blade.get("plane_boundary", {}).get("guest_archetypes", []):
        caps = set(blade.get("archetypes", {}).get(guest, []))
        claimed = {r for r in roles.values() if r in caps}
        claimed |= {roles[u] for u, c in needs.items() if c and (set(c) <= caps or (u in blade.get("any_of", {}) and set(c) & caps))}
        for role in sorted(claimed):
            out.append(f"guest-plane archetype {guest} claims hardware role {role}")
    return out


def main(argv):
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    path = argv[1] if len(argv) > 1 else os.path.join(root, "usr/share/mios/mios.toml")
    with open(path, "rb") as f:
        doc = tomllib.load(f)
    found = violations(doc) + hardware_role_violations(doc, root)
    for v in found:
        print("VIOLATION:", v)
    if not found:
        print("plane boundary: ok")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
