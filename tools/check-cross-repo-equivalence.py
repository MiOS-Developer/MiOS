#!/usr/bin/env python3
# AI-hint: Law 15 cross-repo equivalence gate: hashes the [dotfiles.registry] section and the theme templates/fixtures trees in mios.git and the sibling mios-bootstrap checkout; fails on any divergence.
# AI-doc: installation/UNIFY.md
"""Law 15 equivalence gate. Config: [dotfiles.cross_repo] in mios.toml.

usage: check-cross-repo-equivalence.py [--root DIR] [--bootstrap DIR]
exit 0 = identical or sibling absent (skipped); 1 = divergence; 2 = usage/config error.
"""
import argparse
import hashlib
import json
import os
import sys
import tomllib
from pathlib import Path

SSOT = "usr/share/mios/mios.toml"


def load(path):
    with open(path, "rb") as fh:
        return tomllib.load(fh)


def cfg(root):
    c = load(root / SSOT).get("dotfiles", {}).get("cross_repo")
    if not c:
        raise SystemExit("[dotfiles.cross_repo] missing from the SSOT")
    return c


def find_toml(repo, candidates):
    for rel in candidates:
        if (repo / rel).is_file():
            return repo / rel
    return None


def registry_hash(repo, candidates, table):
    path = find_toml(repo, candidates)
    if path is None:
        return None
    node = load(path)
    for part in table.split("."):
        node = node.get(part) if isinstance(node, dict) else None
        if node is None:
            return None
    return hashlib.sha256(json.dumps(node, sort_keys=True).encode()).hexdigest()


def tree_hashes(repo, rel):
    base = repo / rel
    if not base.is_dir():
        return None
    return {str(p.relative_to(base)): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in sorted(base.rglob("*")) if p.is_file()}


def compare(root, boot, c):
    bad = []
    cands = c["toml_candidates"]
    a = registry_hash(root, cands, c["registry_table"])
    b = registry_hash(boot, cands, c["registry_table"])
    if a != b:
        bad.append(f"[{c['registry_table']}] differs (mios.git {str(a)[:12]} vs bootstrap {str(b)[:12]})")
    for rel in c["trees"]:
        ta, tb = tree_hashes(root, rel), tree_hashes(boot, rel)
        if ta is None or tb is None:
            if ta != tb:
                bad.append(f"{rel}: absent in {'bootstrap' if tb is None else 'mios.git'}")
            continue
        for name in sorted(set(ta) | set(tb)):
            if ta.get(name) != tb.get(name):
                side = "only in mios.git" if name not in tb else "only in bootstrap" if name not in ta else "bytes differ"
                bad.append(f"{rel}/{name}: {side}")
    return bad


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", default=str(Path(__file__).resolve().parent.parent))
    ap.add_argument("--bootstrap")
    ns = ap.parse_args(argv)
    root = Path(ns.root)
    c = cfg(root)
    boot = ns.bootstrap or os.environ.get(c["env"]) or ""
    if not boot:
        for cand in c["sibling_candidates"]:
            p = (root / cand).resolve() if not cand.startswith("/") else Path(cand)
            if p.is_dir():
                boot = str(p)
                break
    if not boot or not Path(boot).is_dir():
        print("cross-repo equivalence: sibling mios-bootstrap not present; skipped")
        return 0
    bad = compare(root, Path(boot), c)
    for line in bad:
        print(f"DIVERGED {line}")
    if bad:
        return 1
    print(f"cross-repo equivalence: registry and {len(c['trees'])} trees identical in {boot}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
