#!/usr/bin/env python3
# AI-hint: TD-8 gate. Re-derives line-count claims ("~26k", "8,961 lines", "9k-ln") written next to a tracked file path in docs and fails when they deviate from the real line count beyond [drift.doc_metrics].tolerance_pct.
# AI-doc: usr/share/doc/mios/reference/audit-tech-debt.md
# AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh
"""Doc metric re-derivation gate. Degrades open without git; exempt a claim with the marker on its line or the line above."""
from __future__ import annotations

import os
import re
import subprocess
import sys

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    import tomli as tomllib  # type: ignore

PATH_RE = re.compile(r"[\w./-]+\.(?:py|sh|rs|toml|md|yaml|yml|json|container|service|js|c|h)\b")
CLAIM_RE = re.compile(
    r"(?<![\w.])~?(\d[\d,]*(?:\.\d+)?)\s*(k)?\s*(?:(?:-|\s)?(lines?|ln|loc)\b|(?=\)|[\s,;.\"']|$))",
    re.I)


def load_cfg(root):
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as f:
        return tomllib.load(f).get("drift", {}).get("doc_metrics", {})


def tracked(root):
    try:
        out = subprocess.run(["git", "-C", root, "ls-files"], capture_output=True, text=True, timeout=60)
    except (OSError, subprocess.SubprocessError):
        return None
    return out.stdout.splitlines() if out.returncode == 0 else None


def count_lines(path):
    try:
        with open(path, "rb") as f:
            return sum(1 for _ in f)
    except OSError:
        return None


def claims(line, window):
    """Yield (path_token, claimed_value, raw) for each count claim after a path mention."""
    for m in PATH_RE.finditer(line):
        tail = line[m.end(): m.end() + window]
        # stop at the next path mention so a claim binds to its nearest file
        nxt = PATH_RE.search(tail)
        if nxt:
            tail = tail[: nxt.start()]
        for c in CLAIM_RE.finditer(tail):
            num, k, unit = c.group(1), c.group(2), c.group(3)
            if not (k or unit):
                continue
            if c.group(0).lstrip().startswith("~") is False and not unit and k:
                pass
            val = float(num.replace(",", "")) * (1000 if k else 1)
            yield m.group(0), val, c.group(0).strip()


def resolve(token, files, by_base):
    if token in files:
        return token
    hits = by_base.get(os.path.basename(token), [])
    return hits[0] if len(hits) == 1 else None


def check(root):
    cfg = load_cfg(root)
    tol = float(cfg.get("tolerance_pct", 25)) / 100.0
    marker = cfg.get("exempt_marker", "doc-metric: ignore")
    window = int(cfg.get("window_chars", 90))
    files = tracked(root)
    if files is None:
        print("check_doc_metric_derivation: git unavailable; skipped (degrade-open)")
        return 0
    fset = set(files)
    by_base = {}
    for f in files:
        by_base.setdefault(os.path.basename(f), []).append(f)
    roots = cfg.get("scan_roots", [])
    exts = tuple(g.lstrip("*") for g in cfg.get("scan_globs", ["*.md"]))
    docs = [f for f in files if f.endswith(exts) and any(f == r or f.startswith(r.rstrip("/") + "/") for r in roots)]
    bad = []
    cache = {}
    for doc in docs:
        try:
            lines = open(os.path.join(root, doc), encoding="utf-8", errors="replace").read().splitlines()
        except OSError:
            continue
        for i, line in enumerate(lines):
            if marker in line or (i and marker in lines[i - 1]):
                continue
            for token, val, raw in claims(line, window):
                tgt = resolve(token, fset, by_base)
                if not tgt:
                    continue
                if tgt not in cache:
                    cache[tgt] = count_lines(os.path.join(root, tgt))
                real = cache[tgt]
                if not real:
                    continue
                if abs(val - real) / real > tol:
                    bad.append(f"{doc}:{i + 1}: {tgt} claimed {raw!r} (~{int(val)}) but has {real} lines")
    if bad:
        print("\n".join(bad))
        return 1
    print(f"doc metric claims match real line counts ({len(docs)} docs scanned)")
    return 0


def main(argv):
    root = os.environ.get("MIOS_DRIFT_ROOT") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    return check(root)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
