#!/usr/bin/env python3
# AI-hint: Lists tracked files or walks filesystem trees under one explicit enumeration contract (git-index vs filesystem-walk with canonical skip rules).
# AI-related: tools/drift-checks.py, tools/check-testhygiene.py, tools/check-docs.py, tools/ci-suites.py
# AI-functions: tracked, walk_tree
"""One enumeration contract for "the files in this tree" (task_2434):
`tracked()` reads `git ls-files` (tracked surface/ratchets; raises on error or
empty listing, see f66e6efc); `walk_tree()` walks disk with `WALK_SKIP_DIRS`
pruning for built images, install trees, rendered outputs, and non-git fixtures.
"""
from __future__ import annotations

import os, subprocess

WALK_SKIP_DIRS: frozenset[str] = frozenset({
    ".git", ".worktrees", ".devloop", ".agents", ".work", ".artifacts", ".cargo",
    ".rustup", ".venv", ".tmp.driveupload", "__pycache__", "node_modules", "target", "vendored",
})
def walk_tree(start: str, *, skip_dirs: frozenset[str] = WALK_SKIP_DIRS, extra_skip: tuple[str, ...] = (), skip_dotfiles: bool = False, skip_nested_repos: bool = True, onerror=None):
    """Deterministic filesystem walk pruning WALK_SKIP_DIRS and nested git repos."""
    excluded = skip_dirs | frozenset(extra_skip) if extra_skip else skip_dirs
    for dirpath, dirnames, filenames in os.walk(start, onerror=onerror, followlinks=False):
        if skip_nested_repos and dirpath != start and (".git" in dirnames or ".git" in filenames):
            dirnames[:] = []
            continue
        dirnames[:] = sorted(d for d in dirnames if d not in excluded and (not skip_dotfiles or not d.startswith(".")))
        yield dirpath, sorted(filenames)


class GitUnavailable(RuntimeError):
    """git could not enumerate the tree, so no scan of it means anything."""


def tracked(root: str, *pathspec: str) -> list:
    """Tracked paths under root, slash-separated. Raises GitUnavailable."""
    cmd = ["git", "-C", root, "ls-files", *pathspec]
    p = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if p.returncode != 0:
        raise GitUnavailable(
            "git ls-files failed in %s (exit %d): %s"
            % (root, p.returncode, (p.stderr or "").strip() or "no message"))
    paths = [l.strip().replace(os.sep, "/") for l in p.stdout.splitlines() if l.strip()]
    if not paths:
        raise GitUnavailable(
            "git ls-files listed no tracked file in %s%s, so nothing would be "
            "scanned and the result would be clean for the wrong reason"
            % (root, (" for " + " ".join(pathspec)) if pathspec else ""))
    return paths
