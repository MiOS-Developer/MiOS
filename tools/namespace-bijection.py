#!/usr/bin/env python3
# AI-hint: Fails when one MIOS_* env name is derived from two distinct SSOT dotted paths, unless allowlisted.
# AI-related: usr/lib/mios/mios_toml.py, usr/share/mios/mios.toml, automation/98-drift-checks.sh
"""Namespace injectivity gate: path -> {canonical, aliases} must not share names.

Usage: namespace-bijection.py [ROOT] [TOML]   (exit 1 on any unlisted collision)
Allowlist: [namespace_bijection].allowed in the SSOT, entries "MIOS_NAME" (a
name any set of paths may share); stale entries (no longer colliding) fail too.
"""
import collections
import os
import sys
import tomllib


def collisions(data, mt):
    seen = collections.defaultdict(set)
    for path, _ in mt.walk(data):
        for name in [mt.canonical_name(path)] + list(mt.get_aliases(path)):
            seen[name].add(path)
    return {n: sorted(p) for n, p in seen.items() if len(p) > 1}


def check(data, mt):
    allowed = set(data.get("namespace_bijection", {}).get("allowed", []))
    found = collisions(data, mt)
    errs = [f"{n} is derived from {', '.join(p)}" for n, p in sorted(found.items()) if n not in allowed]
    errs += [f"allowlist entry {n} no longer collides; remove it" for n in sorted(allowed - set(found))]
    return errs


def main(argv):
    root = os.path.abspath(argv[1] if len(argv) > 1 else os.path.join(os.path.dirname(__file__), ".."))
    toml = argv[2] if len(argv) > 2 else os.path.join(root, "usr/share/mios/mios.toml")
    sys.path.insert(0, os.path.join(root, "usr/lib/mios"))
    import mios_toml as mt
    with open(toml, "rb") as fh:
        errs = check(tomllib.load(fh), mt)
    for e in errs:
        print(f"[namespace-bijection] {e}", file=sys.stderr)
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
