#!/usr/bin/env python3
# AI-hint: Cross-repo parity gate (Law 15): [templates.*] keys and usr/share/mios/templates/ bytes must match mios-bootstrap, or be declared in [templates_parity].
# AI-related: /usr/share/mios/mios.toml, automation/98-drift-checks.sh, tests/test-task-1907-cross-repo-parity-gate.py, mios-bootstrap
"""Compare the template surface of this checkout with a mios-bootstrap checkout.

usage: templates-parity.py [--root DIR] [--sibling DIR]

The sibling is --sibling, else $MIOS_BOOTSTRAP_ROOT, else ../mios-bootstrap.
Absent sibling: prints a SOFT skip and exits 0. Divergence: prints each
difference to stderr and exits 1. Declared divergence lives in the
[templates_parity] SSOT table (escape hatch, needs a non-empty `reason`).
"""
import argparse
import os
import sys
import tomllib

SSOT = "usr/share/mios/mios.toml"
TDIR = "usr/share/mios/templates"
SIB_SSOT = ("mios.toml", SSOT)


def _load(path):
    with open(path, "rb") as f:
        return tomllib.load(f)


def _files(base):
    out = {}
    top = os.path.join(base, TDIR)
    for d, _, names in os.walk(top):
        for n in names:
            p = os.path.join(d, n)
            with open(p, "rb") as f:
                out[os.path.relpath(p, top).replace(os.sep, "/")] = f.read()
    return out


def compare(root, sibling):
    """Return (violations, note). sibling None/absent -> SOFT skip."""
    if not sibling or not os.path.isdir(sibling):
        return [], "SOFT skip: mios-bootstrap checkout not found (set MIOS_BOOTSTRAP_ROOT)"
    here = _load(os.path.join(root, SSOT))
    sib_path = next((os.path.join(sibling, c) for c in SIB_SSOT
                     if os.path.isfile(os.path.join(sibling, c))), None)
    if sib_path is None:
        return [], "SOFT skip: sibling has no mios.toml"
    there = _load(sib_path)
    decl = here.get("templates_parity", {})
    only_here = set(decl.get("mios_only_keys", []))
    only_there = set(decl.get("bootstrap_only_keys", []))
    diverged = set(decl.get("diverged_files", []))
    viol = []
    if (only_here or only_there or diverged) and not str(decl.get("reason", "")).strip():
        viol.append("[templates_parity] declares divergence but `reason` is empty")
    ka, kb = set(here.get("templates", {})), set(there.get("templates", {}))
    for k in sorted(ka - kb - only_here):
        viol.append("[templates.%s] only in mios.git (declare in mios_only_keys or mirror it)" % k)
    for k in sorted(kb - ka - only_there):
        viol.append("[templates.%s] only in mios-bootstrap (declare in bootstrap_only_keys or mirror it)" % k)
    fa, fb = _files(root), _files(sibling)
    for f in sorted(set(fa) | set(fb)):
        if f in diverged:
            continue
        if f not in fb:
            viol.append("%s/%s missing in mios-bootstrap" % (TDIR, f))
        elif f not in fa:
            viol.append("%s/%s missing in mios.git" % (TDIR, f))
        elif fa[f] != fb[f]:
            viol.append("%s/%s bytes differ between the repos" % (TDIR, f))
    return viol, "%d template keys, %d template files compared" % (len(ka & kb), len(set(fa) & set(fb)))


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", default=os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")))
    ap.add_argument("--sibling", default=os.environ.get("MIOS_BOOTSTRAP_ROOT") or None)
    a = ap.parse_args(argv)
    sib = a.sibling or os.path.join(a.root, "..", "mios-bootstrap")
    viol, note = compare(a.root, sib)
    if viol:
        for v in viol:
            print("    " + v, file=sys.stderr)
        return 1
    print("[templates-parity] " + note)
    return 0


if __name__ == "__main__":
    sys.exit(main())
