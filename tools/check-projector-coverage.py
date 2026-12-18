#!/usr/bin/env python3
# AI-hint: Gate check_projector_coverage: every projected artifact is claimed by a [dotfiles.registry.*] surface and every demoted producer hands off to the engine.
# AI-related: /usr/share/mios/mios.toml, automation/98-drift-checks.sh, tests/test-task-2029-check-projector-coverage-prove.py
"""Reads [projector_coverage] from the SSOT under MIOS_DRIFT_ROOT (default: repo root).

Exit 1 with one line per violation. A path listed in [projector_coverage.pending]
is excused while its gap is open and is itself a violation once the gap closes.
"""
import os
import sys
import tomllib

ROOT = os.environ.get("MIOS_DRIFT_ROOT") or os.path.abspath(
    os.path.join(os.path.dirname(__file__), ".."))


def check(root):
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        ssot = tomllib.load(fh)
    cfg = ssot["projector_coverage"]
    token = cfg["handoff_token"]
    pending = cfg.get("pending", {})
    targets = [str(s.get("target", "")).strip("/")
               for s in ssot.get("dotfiles", {}).get("registry", {}).values()
               if isinstance(s, dict)]
    out = []
    for art in cfg["artifacts"]:
        a = art.strip("/")
        claimed = any(t == a or t.startswith(a + "/") for t in targets)
        if claimed and art in pending:
            out.append(f"{art}: now claimed by a registry surface -- drop it from [projector_coverage.pending] ({pending[art]})")
        elif not claimed and art not in pending:
            out.append(f"{art}: no [dotfiles.registry.*] surface claims this projected artifact")
    for prod in cfg["producers"]:
        path = os.path.join(root, prod)
        try:
            with open(path, encoding="utf-8", errors="replace") as fh:
                handed = token in fh.read()
        except OSError:
            handed = None  # producer deleted: nothing renders standalone
        if handed and prod in pending:
            out.append(f"{prod}: now hands off to `{token}` -- drop it from [projector_coverage.pending] ({pending[prod]})")
        elif handed is False and prod not in pending:
            out.append(f"{prod}: renders standalone; it must hand off to `{token}`")
    return out


if __name__ == "__main__":
    v = check(ROOT)
    for line in v:
        print(line)
    if v:
        sys.exit(1)
    print("every projected artifact is on the registry and every demoted producer hands off")
