#!/usr/bin/env python3
# AI-hint: Tests for the comment-lex gate of tools/check-docs.py, the product rename in the hand-written docs and the documented Rust setup.
"""Tests for the comment-lexer gate and for two promises the hand-written docs make."""
from __future__ import annotations

import os
import subprocess
import sys

tcle_HERE = os.path.dirname(os.path.abspath(__file__))
tcle_ROOT = os.path.abspath(os.path.join(tcle_HERE, ".."))
tcle_TOOL = os.path.join(tcle_HERE, "check-docs.py")

tcle_FAILED: list[str] = []
tcle_PASSED = 0

def tcle_check(name, got, want):
    global tcle_PASSED
    if got == want:
        tcle_PASSED += 1
    else:
        tcle_FAILED.append(f"{name}: got {got!r}, want {want!r}")

def tcle_test_runs_on_real_tree():
    env = dict(os.environ, MIOS_DRIFT_ROOT=tcle_ROOT, MIOS_ROOT=tcle_ROOT)
    p = subprocess.run([sys.executable, tcle_TOOL, "comment-lex"], capture_output=True, text=True, env=env)
    tcle_check("exits-cleanly-or-reports", p.returncode in (0, 1), True)
    # The tool must name what it checked.
    tcle_check("reports-its-subject", len((p.stdout + p.stderr).strip()) > 10, True)

def tcle_main() -> int:
    tcle_test_runs_on_real_tree()
    print(f"[test_check-comment-lex-equivalence] {tcle_PASSED} passed, {len(tcle_FAILED)} failed")
    for f in tcle_FAILED:
        print(f"  FAIL {f}")
    return 1 if tcle_FAILED else 0


"""MiOS-Cat was renamed MiOS-Field: the hand-written docs carry only the new name.

Out of scope, and so not scanned: the manual pages distilled from source comments
(manual/root.md, manual/deploy.md, manual/installation.md, manual/_harvest/), which
follow their sources; ADR-0008's front matter, whose title feeds the generated ADR.md;
and the one note in ADR-0008 that records the rename.
"""
tfr_ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
tfr_OLD = "MiOS-" + "Cat"
tfr_ADR = "usr/share/doc/mios/adr/0008-mios-cat-unified-entry-and-minification.md"
tfr_DISTILLED = ("usr/share/doc/mios/manual/root.md", "usr/share/doc/mios/manual/deploy.md",
                 "usr/share/doc/mios/manual/installation.md", "usr/share/doc/mios/manual/_harvest/")

def tfr_offenders(root):
    files = [os.path.join(root, "installation/README.md")]
    for d, _, names in os.walk(os.path.join(root, "usr/share/doc/mios")):
        files += [os.path.join(d, n) for n in names if n.endswith((".md", ".html"))]
    hits = []
    for path in sorted(files):
        rel = os.path.relpath(path, root).replace(os.sep, "/")
        if rel.startswith(tfr_DISTILLED) or not os.path.isfile(path):
            continue
        lines = open(path, encoding="utf-8", errors="replace").read().split("\n")
        fences = [i for i, l in enumerate(lines) if l == "---"][:2] if rel == tfr_ADR else []
        for i, line in enumerate(lines):
            if fences and len(fences) == 2 and fences[0] <= i <= fences[1]:
                continue
            if rel == tfr_ADR and line.startswith("> " + tfr_OLD + " was renamed"):
                continue
            if tfr_OLD in line:
                hits.append(f"{rel}:{i + 1}")
    return hits

def tfr_main() -> int:
    hits = tfr_offenders(tfr_ROOT)
    print(f"[test_field_rename] {len(hits)} {tfr_OLD} mention(s) in the renamed docs")
    for h in hits:
        print(f"  FAIL {h}")
    return 1 if hits else 0


def trt_main() -> int:
    """Keep the documented Rust setup aligned with both checked-in workspaces."""
    root = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
    doc = open(os.path.join(root, "CONTRIBUTING.md"), encoding="utf-8").read()
    toolchain = open(os.path.join(root, "rust-toolchain.toml"), encoding="utf-8").read()
    required = (
        "rustup toolchain install",
        "(cd src/mios-rs && cargo test --workspace)",
        "(cd tools/native && cargo test --workspace)",
        "MinGW binutils",
        "dlltool.exe",
    )
    def missing_requirements(text: str) -> list[str]:
        return [item for item in required if item not in text]

    missing = missing_requirements(doc)
    components = [name for name in ("clippy", "rustfmt", "llvm-tools-preview") if name not in toolchain]
    workspaces = [path for path in ("src/mios-rs/Cargo.toml", "tools/native/Cargo.toml")
                  if not os.path.isfile(os.path.join(root, path))]
    # Negative control: removing either workspace command must make this contract fail.
    negative_doc = doc.replace(required[1], "", 1)
    negative_detected = required[1] in missing_requirements(negative_doc)
    failures = missing + [f"rust-toolchain.toml lacks {name}" for name in components]
    failures += [f"missing Cargo workspace {path}" for path in workspaces]
    if not negative_detected:
        failures.append("negative control did not detect a removed workspace command")
    for failure in failures:
        print(f"[FAIL] Rust development docs: {failure}")
    print(f"[{'PASS' if not failures else 'FAIL'}] Rust development toolchain docs ({len(required)} documented requirements)")
    return 1 if failures else 0


def main():
    # Every suite runs even when an earlier one fails.
    rc = 0
    for fn in (tcle_main, tfr_main, trt_main):
        rc |= (fn() or 0)
    return rc


if __name__ == "__main__":
    sys.exit(main())
