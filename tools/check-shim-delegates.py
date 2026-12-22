#!/usr/bin/env python3
# AI-hint: check_shim_delegates (task 2185) -- a [langx.ported.<name>] entry with a `crate` must exec that crate's binary and the crate must be a resolved cargo workspace member.
# AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, usr/libexec/mios/vfio-check.sh
"""Usage: check-shim-delegates.py   (env MIOS_DRIFT_ROOT = repo root)

Complements check_langx_shim_retirement (line budget + exec-only body). For each
[langx.ported.<name>] with a `crate` field: the shim named by `bash` has a non-comment
`exec` line whose command word is the crate binary (path, ${VAR:-LIT} fallback or bare
name), and the crate is a member of the tools/native or src/mios-rs workspace with a
src entry point. Never runs cargo. Exit 1, one line per offence.
"""
import glob
import os
import re
import sys
import tomllib

ROOT = os.environ.get("MIOS_DRIFT_ROOT") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORKSPACES = ("tools/native", "src/mios-rs")


def _load(path):
    with open(path, "rb") as f:
        return tomllib.load(f)


def members(root):
    """crate name -> package dir for every resolved workspace member."""
    out = {}
    for ws in WORKSPACES:
        man = os.path.join(root, ws, "Cargo.toml")
        if not os.path.isfile(man):
            continue
        ws_t = _load(man).get("workspace", {})
        excl = {os.path.normpath(os.path.join(root, ws, e)) for e in ws_t.get("exclude", [])}
        for pat in ws_t.get("members", []):
            for d in sorted(glob.glob(os.path.join(root, ws, pat))):
                if os.path.normpath(d) in excl:
                    continue
                cm = os.path.join(d, "Cargo.toml")
                if os.path.isfile(cm):
                    out[_load(cm).get("package", {}).get("name", os.path.basename(d))] = d
    return out


def execs_crate(lines, crate):
    word = re.compile(r"(^|[/\s{}:\-\"'])%s([\s\"'}]|$)" % re.escape(crate))
    for ln in lines:
        s = ln.strip()
        if s.startswith("#") or not re.match(r"exec\s", s):
            continue
        cmd = s[4:].strip().split(None, 1)[0] if s[4:].strip() else ""
        if word.search(cmd):
            return True
    return False


def offences(root):
    cfg = _load(os.path.join(root, "usr/share/mios/mios.toml"))
    ported = cfg.get("langx", {}).get("ported", {})
    mem = members(root)
    bad, n = [], 0
    for name, ent in sorted(ported.items()):
        crate = ent.get("crate")
        if not crate:
            continue
        n += 1
        rel = ent.get("bash", "")
        path = os.path.join(root, rel)
        if not rel or not os.path.isfile(path):
            bad.append("%s: shim %s is missing" % (name, rel))
        else:
            with open(path, encoding="utf-8", errors="replace") as f:
                if not execs_crate(f.read().splitlines(), crate):
                    bad.append("%s: %s has no `exec` line dispatching to %s" % (name, rel, crate))
        d = mem.get(crate)
        if d is None:
            bad.append("%s: crate %s is not a workspace member of %s" % (name, crate, " or ".join(WORKSPACES)))
        elif not any(os.path.isfile(os.path.join(d, "src", s)) for s in ("main.rs", "lib.rs")):
            bad.append("%s: crate %s has no src/main.rs or src/lib.rs" % (name, crate))
    return bad, n


def main():
    bad, n = offences(ROOT)
    if bad:
        print("\n".join(bad))
        return 1
    print("%d ported verb(s) exec a workspace-member crate" % n)
    return 0


if __name__ == "__main__":
    sys.exit(main())
