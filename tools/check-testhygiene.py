#!/usr/bin/env python3
# AI-hint: Temporary-directory hygiene of the Python tests: temp-fixture-cleanup (every mkdtemp() directory is removed) and failure-path-cleanup (also when the test fails). The subcommand selects the gate.
# AI-doc: usr/share/doc/mios/manual/tools.md
"""Temp-fixture hygiene gates. One module, one subcommand per gate."""
from __future__ import annotations

import ast
import os
import re
import sys

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    import tomli as tomllib  # type: ignore

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mios_tracked import tracked, GitUnavailable  # noqa: E402

tfc_MARKERS = ("rmtree", "TemporaryDirectory", "addCleanup", "_mkdtemp_cleaned",
           "_cleanup_fixtures")
tfc_MAKER = "mkdtemp"

# A file-level cleanup marker proves nothing about any one directory: an rmtree
# of one says nothing about another. So every mkdtemp() call is also traced on
# its own, and its directory counts as removed only when
#   * it is bound to a name or attribute -- through Path()/str()/realpath()/
#     os.path.join(d, ...) and `x or mkdtemp()` -- that a removal reads: an
#     rmtree/rmdir call, a registration that passes one (addCleanup,
#     addClassCleanup or atexit.register with shutil.rmtree), a helper in the
#     file that removes its own parameter, or a loop that removes each member of
#     a container the name is added to. A local name must be removed inside the
#     function that bound it; a module global or an attribute anywhere in the file;
#   * or it is made inside (dir=) a directory that is itself removed, or a
#     TemporaryDirectory, which removes itself;
#   * or it is returned, and every call of the returning function in the file
#     binds and removes the result;
#   * or the module replaces <tempfile>.mkdtemp with a function of its own that
#     removes what it makes.
tfc__WRAPS = frozenset({"Path", "PurePath", "str", "fspath", "realpath", "abspath",
                        "normpath", "expanduser", "resolve", "absolute", "join"})
tfc__REMOVERS = frozenset({"rmtree", "rmdir"})
tfc__FUNCS = (ast.FunctionDef, ast.AsyncFunctionDef)
tfc__SCOPES = tfc__FUNCS + (ast.Lambda,)


def tfc__name(node):
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        return node.attr
    return None


def tfc__key(node):
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        return "." + node.attr
    return None


def tfc__refs(exprs):
    """What the expressions read as values: names ("d") and attributes (".tmp").
    A callee (os.path.dirname) and the object an attribute hangs off (self) are
    not values of their own."""
    out, skip = set(), set()
    for e in exprs:
        for n in ast.walk(e):
            if isinstance(n, ast.Call):
                skip.update(map(id, ast.walk(n.func)))
            elif isinstance(n, ast.Attribute) and isinstance(n.value, ast.Name):
                skip.add(id(n.value))
        for n in ast.walk(e):
            key = tfc__key(n)
            if key and id(n) not in skip:
                out.add(key)
    return out


def tfc_uncleaned(source, failsafe=False):
    """Line numbers of the mkdtemp() calls in `source` whose directory nothing
    removes (see the rules above). Raises SyntaxError for unparsable source."""
    tree = ast.parse(source)
    parent = {c: p for p in ast.walk(tree) for c in ast.iter_child_nodes(p)}
    calls = [n for n in ast.walk(tree) if isinstance(n, ast.Call)]
    funcs = [n for n in ast.walk(tree) if isinstance(n, tfc__FUNCS)]

    def within(node, top):
        while node is not None and node is not top:
            node = parent.get(node)
        return node is top

    def scope(node):
        node = parent.get(node)
        while node is not None and not isinstance(node, tfc__SCOPES):
            node = parent.get(node)
        return tree if node is None else node

    def removals(removers):
        found = []
        for n in calls:
            vals = list(n.args) + [k.value for k in n.keywords]
            if tfc__name(n.func) in removers:
                if not vals and isinstance(n.func, ast.Attribute):
                    vals = [n.func.value]  # Path(d).rmdir()
                found.append((n, tfc__refs(vals)))
            elif any(tfc__name(a) in removers for a in n.args if not isinstance(a, ast.Call)):
                found.append((n, tfc__refs([a for a in vals if tfc__name(a) not in removers])))
        return found

    # A helper that removes one of its own parameters removes what it is given.
    removers = set(tfc__REMOVERS)
    while True:
        found = removals(removers)
        more = set()
        for f in funcs:
            params = {a.arg for a in f.args.posonlyargs + f.args.args + f.args.kwonlyargs}
            params = (params | {a.arg for a in (f.args.vararg,) if a}) - {"self", "cls"}
            if f.name not in removers and any(refs & params and within(r, f) for r, refs in found):
                more.add(f.name)
        if not more:
            break
        removers |= more
    # `for d in DIRS: rmtree(d)` removes DIRS's members, and whatever is added to DIRS.
    containers = set()
    for n in ast.walk(tree):
        if isinstance(n, (ast.For, ast.AsyncFor)) and isinstance(n.target, ast.Name) and any(
                n.target.id in refs and within(r, n) for r, refs in found):
            members = tfc__refs([n.iter])
            found.append((n, members))
            containers |= members
    for n in calls:
        if (isinstance(n.func, ast.Attribute) and n.func.attr in ("append", "add", "extend", "insert")
                and tfc__key(n.func.value) in containers):
            found.append((n, tfc__refs(n.args)))

    def binds(top, key):
        return any((isinstance(n, ast.Name) and n.id == key and isinstance(n.ctx, ast.Store)
                    or isinstance(n, ast.arg) and n.arg == key) and scope(n) is top for n in ast.walk(top))

    def removed(key, site):
        if key.startswith("."):
            return any(key in refs for _, refs in found)
        top = scope(site)
        if top is not tree and scope(top) is tree and not binds(top, key):
            # The module's name, so not the local of another function that is called the same.
            return any(key in refs and safe(r) and (scope(r) is tree or not binds(scope(r), key)) for r, refs in found)
        if top is not tree and any(isinstance(g, ast.Global) and key in g.names for g in ast.walk(top)):
            top = tree
        return any(key in refs and within(r, top) and safe(r) for r, refs in found)

    def safe(r):
        """Failure-path check (failsafe=True): a removal only counts when it runs
        after a raising test -- in a finally:, a registration (addCleanup,
        atexit.register), or a tearDown/cleanup function."""
        if not failsafe:
            return True
        n = r
        while n is not None:
            up = parent.get(n)
            if isinstance(up, ast.Try) and n in up.finalbody:
                return True
            if isinstance(n, tfc__FUNCS) and re.search(r"tear_?down|cleanup", n.name, re.I):
                return True
            n = up
        return isinstance(r, ast.Call) and tfc__name(r.func) in (
            "addCleanup", "addClassCleanup", "register", "enterContext", "callback")

    # The names of a TemporaryDirectory: `with T() as d`, `d = T().name`, and `t = T()` with `d = t.name`.
    def is_temporary(node):
        return isinstance(node, ast.Call) and tfc__name(node.func) == "TemporaryDirectory"

    assigned = [(t, n.value) for n in ast.walk(tree) if isinstance(n, ast.Assign) for t in n.targets]
    objects = {(tfc__key(t), scope(t)) for t, v in assigned if is_temporary(v)}
    temporary = {(tfc__key(t), scope(t)) for t, v in assigned if isinstance(v, ast.Attribute) and v.attr == "name"
                 and (is_temporary(v.value) or (tfc__key(v.value), scope(t)) in objects)}
    temporary |= {(tfc__key(n.optional_vars), scope(n)) for n in ast.walk(tree)
                  if isinstance(n, ast.withitem) and n.optional_vars and is_temporary(n.context_expr)}

    def in_temporary(key, site):
        return any(key == k and (key.startswith(".") or top is scope(site)) for k, top in temporary)

    wrapped = any(
        isinstance(n, ast.Assign) and isinstance(n.value, ast.Name)
        and any(isinstance(t, ast.Attribute) and t.attr == tfc_MAKER for t in n.targets)
        and any(f.name == n.value.id and any(within(r, f) for r, _ in found) for f in funcs)
        for n in ast.walk(tree))

    def holder(node):
        """The statement that keeps `node`'s value, past the transparent wrappers."""
        while True:
            up = parent.get(node)
            if (isinstance(up, ast.Call) and up.args and up.args[0] is node
                    and tfc__name(up.func) in tfc__WRAPS):
                node = up
            elif (isinstance(up, ast.Attribute) and up.attr in tfc__WRAPS
                  and isinstance(parent.get(up), ast.Call) and parent[up].func is up):
                node = parent[up]
            elif isinstance(up, ast.BoolOp) or (isinstance(up, ast.IfExp) and node is not up.test):
                node = up
            else:
                return up

    def cleaned(call, seen):
        if tfc__name(call.func) == tfc_MAKER:
            if wrapped and isinstance(call.func, ast.Attribute):
                return True
            inside = [k.value for k in call.keywords if k.arg == "dir"] + call.args[2:3]
            if any(removed(k, call) or in_temporary(k, call) for k in tfc__refs(inside)):
                return True
        up = holder(call)
        if isinstance(up, ast.Return):
            return owner_removes(scope(call), seen)
        targets = up.targets if isinstance(up, ast.Assign) else [up.target] if isinstance(up, ast.AnnAssign) else []
        keys = {tfc__key(t) for t in targets} - {None}
        if not keys:
            return False
        if any(removed(k, call) for k in keys):
            return True
        f = scope(call)
        return f is not tree and any(
            isinstance(r, ast.Return) and r.value is not None and scope(r) is f
            and keys & tfc__refs([r.value]) for r in ast.walk(f)) and owner_removes(f, seen)

    def owner_removes(f, seen):
        if not isinstance(f, tfc__FUNCS) or f.name in seen:
            return False
        # A function of the same name in another scope has calls of its own.
        sites = [n for n in calls if tfc__name(n.func) == f.name and within(n, scope(f))]
        return bool(sites) and all(cleaned(s, seen | {f.name}) for s in sites)

    return sorted(n.lineno for n in calls
                  if tfc__name(n.func) == tfc_MAKER and not cleaned(n, frozenset()))

def tfc_main(failsafe=False) -> int:
    root = os.environ.get("MIOS_DRIFT_ROOT") or os.getcwd()
    try:
        paths = tracked(root, "tools/test_*.py", "tests/*.py",
                        "usr/lib/mios/agent-pipe/test_*.py",
                        "usr/libexec/mios/test_*.py")
    except GitUnavailable as exc:
        print("check-temp-fixture-cleanup: %s" % exc, file=sys.stderr)
        return 1
    viol = []
    for rel in sorted(paths):
        full = os.path.join(root, rel)
        try:
            with open(full, encoding="utf-8", errors="ignore") as fh:
                s = fh.read()
        except OSError:
            continue
        if tfc_MAKER not in s or rel.endswith("check-testhygiene.py"):
            continue
        if not failsafe and not any(m in s for m in tfc_MARKERS):
            viol.append("%s makes a temporary directory and never removes it -- "
                        "one survives every run" % rel)
            continue
        try:
            lines = tfc_uncleaned(s, failsafe)
        except SyntaxError as exc:
            viol.append("%s does not parse (%s), so its temporary directories cannot be "
                        "traced" % (rel, exc.msg))
            continue
        viol.extend("%s:%d makes a temporary directory nothing removes -- a removal of "
                    "another directory elsewhere in the file does not count; bind it and "
                    "remove it (rmtree/addCleanup/atexit), or make it inside a removed "
                    "directory (dir=)" % (rel, n) for n in lines)
    if failsafe:
        return tfc_failsafe_verdict(root, viol)
    print("\n".join(viol))
    if viol:
        return 1
    print("[check-temp-fixture-cleanup] every temp-dir fixture is removed",
          file=sys.stderr)
    return 0


def tfc_failsafe_verdict(root, viol) -> int:
    """Ratchet: temp dirs removed only on the passing path may not exceed
    [tests].max_failure_path_leaks (shrink-only)."""
    try:
        with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
            ceiling = (tomllib.load(fh).get("tests") or {}).get("max_failure_path_leaks")
    except (OSError, tomllib.TOMLDecodeError):
        ceiling = None
    if not isinstance(ceiling, int):
        print("mios.toml has no [tests].max_failure_path_leaks -- an absent ceiling is a"
              " failure, not a pass", file=sys.stderr)
        return 1
    if len(viol) > ceiling:
        print("\n".join(viol))
        print(f"failure-path leaks {len(viol)} > ceiling {ceiling}")
        return 1
    print(f"[check-failure-path-cleanup] {len(viol)}/{ceiling} temp dir(s) removed only"
          " on the passing path", file=sys.stderr)
    return 0


_GATES = {"temp-fixture-cleanup": tfc_main, "failure-path-cleanup": lambda: tfc_main(True)}


def main() -> int:
    # An unknown or missing subcommand must FAIL, never report a clean gate.
    if len(sys.argv) < 2 or sys.argv[1] not in _GATES:
        sys.stderr.write("usage: check-testhygiene.py {%s}\n" % "|".join(sorted(_GATES)))
        return 2
    return _GATES[sys.argv.pop(1)]()


if __name__ == "__main__":
    sys.exit(main())
