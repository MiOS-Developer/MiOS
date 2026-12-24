#!/usr/bin/env python3
# AI-hint: Test-and-fixture hygiene gates in one module: leaked fixtures, temp fixture cleanup, negative-test registration, Rust test coverage, schema consumers, tracked-file readability and module length. The subcommand selects the gate.
# AI-doc: usr/share/doc/mios/manual/tools.md
"""Test-and-fixture hygiene gates. One module, one subcommand per gate."""
from __future__ import annotations

import sys


import os
import subprocess
import sys

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    import tomli as tomllib  # type: ignore

# Assembled, never written whole: a literal here would make this file its own
# first violation, which is how four probes in this repository have been found
# to trip the very check that scans for them.
lf_MARKER = "neg" + "test"
# A test that hides a file renames it aside; that suffix is a leak too, and
# a hidden file reads as a deletion rather than as an artefact.
lf_BACKUP_SUFFIXES = (".bak", ".negbak", ".orig", ".rej", ".softtest.bak",
                   ".neg-hidden", ".neg-bak", ".negtmp")

# The harness is allowed to name its own fixtures; that is where they belong.
lf_ALLOWED_PATHS = frozenset({
    "tests/drift-gate-negatives.sh",
    "tools/check-testhygiene.py",
    "automation/98-drift-checks.sh",
    "usr/share/mios/reference/manual-corpus.tsv",
    "automation/manifest.json",
    "tools/manifest.json",
    "specs/manifest.json",
    "root-manifest.json",
})


sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mios_tracked import (tracked, tracked_modes, GitUnavailable, NativeCatalogError,
                          native_install_paths, rooted_resolve)  # noqa: E402

def lf_main() -> int:
    root = os.environ.get("MIOS_DRIFT_ROOT") or os.getcwd()
    viol = []

    try:
        paths = tracked(root)
    except GitUnavailable as exc:
        print("check-leaked-fixtures: %s" % exc, file=sys.stderr)
        return 1

    for path in paths:
        if path.endswith(lf_BACKUP_SUFFIXES):
            viol.append(f"{path}: a backup file is tracked; a negative test left it behind")
        if path in lf_ALLOWED_PATHS:
            continue
        full = os.path.join(root, path)
        try:
            with open(full, encoding="utf-8", errors="ignore") as fh:
                for n, line in enumerate(fh, 1):
                    if lf_MARKER in line:
                        viol.append(f"{path}:{n}: carries an injected test fixture: "
                                    f"{line.strip()[:90]}")
        except (OSError, ValueError):
            continue

    try:
        with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
            ceiling = ((tomllib.load(fh).get("tests") or {}).get("max_leaked_fixtures"))
    except OSError:
        ceiling = None

    if ceiling is None:
        print("mios.toml has no [tests].max_leaked_fixtures -- an absent ceiling is a"
              " broken ratchet, not an open one")
        return 1
    if len(viol) > int(ceiling):
        print("\n".join(viol[:20]))
        if len(viol) > 20:
            print(f"... and {len(viol) - 20} more")
        print(f"leaked fixtures {len(viol)} > ceiling {ceiling}")
        return 1
    print(f"[check-leaked-fixtures] {len(viol)}/{ceiling} leaked fixture(s) in the"
          f" tracked tree", file=sys.stderr)
    return 0


import ast
import os
import subprocess
import sys

tfc_MARKERS = ("rmtree", "TemporaryDirectory", "addCleanup", "_mkdtemp_cleaned",
           "_cleanup_fixtures")
tfc_MAKER = "mkdtemp"

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mios_tracked import tracked, GitUnavailable  # noqa: E402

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
#   * or it is made inside (dir=) a directory that is itself removed;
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

    def removed(key, site):
        if key.startswith("."):
            return any(key in refs for _, refs in found)
        top = scope(site)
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
            if any(removed(k, call) for k in tfc__refs(inside)):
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
        sites = [n for n in calls if tfc__name(n.func) == f.name]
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


import os
import re
import sys
import tomllib

nr_HARNESS = "tests/drift-gate-negatives.sh"
nr_GATE = "automation/98-drift-checks.sh"
nr_TOML = "usr/share/mios/mios.toml"

def nr_main() -> int:
    root = os.environ.get("MIOS_DRIFT_ROOT") or os.getcwd()
    try:
        s = open(os.path.join(root, nr_HARNESS), encoding="utf-8", errors="replace").read()
    except OSError as exc:
        print("%s unreadable: %s" % (nr_HARNESS, exc))
        return 1
    s_harness = s
    defined = set(re.findall(r"^(test_[a-z0-9_]+)\(\)", s, re.M))
    invoked = set(re.findall(r"^\s*_run_test\s+(test_[a-z0-9_]+)\s*$", s, re.M))
    invoked |= set(re.findall(r"^\s*(test_[a-z0-9_]+)\s*$", s, re.M))
    orphans = sorted(defined - invoked)
    if orphans:
        print("negative test(s) defined but never invoked -- coverage that is not:")
        for o in orphans[:15]:
            print("  " + o)
        if len(orphans) > 15:
            print("  ... and %d more" % (len(orphans) - 15))
        return 1
    # The index has always described this gate as "every drift check has a
    # corresponding negative test registered". It only ever detected orphans,
    # so that half went unenforced. Ratchet it: shrink-only, seeded at the
    # measured gap.
    try:
        with open(os.path.join(root, nr_GATE), encoding="utf-8", errors="replace") as fh:
            gate = fh.read()
        with open(os.path.join(root, nr_TOML), "rb") as fh:
            ceiling = tomllib.load(fh)["tests"]["max_checks_without_negative"]
    except (OSError, KeyError) as exc:
        print("cannot read the gate or [tests].max_checks_without_negative: %s" % exc)
        return 1

    body = re.search(r"^main\(\) \{(.*?)^\}", gate, re.S | re.M)
    if not body:
        print("could not locate main() in %s -- the dispatch list is the subject" % nr_GATE)
        return 1
    dispatched = re.findall(r"^[ \t]*(?:_run_check[ \t]+)?(check_[a-z0-9_]+)[ \t]*$", body.group(1), re.M)
    if len(dispatched) < 50:
        print("only %d dispatched checks parsed from main() -- the subject list is wrong"
              % len(dispatched))
        return 1
    uncovered = sorted(set(dispatched) - set(re.findall(r'(?:_neg_gate|\.sh"|"\$[A-Za-z_]\w*")[\s\\]+"?(check_[a-z0-9_]+)\b', s_harness)))
    if len(uncovered) > int(ceiling):
        print("drift checks with no negative test: %d > ceiling %d "
              "(write one, then lower [tests].max_checks_without_negative)"
              % (len(uncovered), ceiling))
        for u in uncovered[:15]:
            print("  " + u)
        return 1

    print("[check-negatives-registered] %d negative test(s), all invoked; "
          "%d/%d dispatched check(s) have none"
          % (len(defined), len(uncovered), ceiling), file=sys.stderr)
    return 0


"""A crate with no tests passes `cargo test` every time.

The workspace run prints `test result: ok. 0 passed` for each such crate, which
reads exactly like a crate whose tests all passed. Ten crates and roughly 5,600
lines are in that state, miosd alone being 3,550 of them, so the suite's green
says far less than it appears to.

The ceiling is shrink-only: a crate may be registered as untested with a reason,
and the count may only fall.
"""
import os
import re
import sys

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    import tomli as tomllib  # type: ignore

rtc_WORKSPACES = ("src/mios-rs", "tools/native")
rtc_TEST_MARKERS = ("#[test]", "#[tokio::test]", "#[rstest]")
rtc_PRIMITIVE_WORDS = {"true", "false", "Ok", "Err", "Some", "None", "self", "Self"}

def rtc_extract_assertions(body: str) -> list[tuple[str, str]]:
    assertions = []
    pattern = re.compile(r'\b(assert(?:_eq|_ne|_matches)?)\s*!\s*\(', re.MULTILINE)
    for match in pattern.finditer(body):
        macro_name = match.group(1)
        start = match.end()
        depth = 1
        i = start
        in_str = False
        str_char = None
        escape = False
        while i < len(body) and depth > 0:
            ch = body[i]
            if escape:
                escape = False
            elif ch == '\\' and in_str:
                escape = True
            elif in_str:
                if ch == str_char:
                    in_str = False
            elif ch in ('"', "'"):
                in_str = True
                str_char = ch
            elif ch == '(':
                depth += 1
            elif ch == ')':
                depth -= 1
            i += 1
        if depth == 0:
            args_str = body[start:i-1]
            assertions.append((macro_name, args_str))
    return assertions

def rtc_is_meaningful_assertion(args_str: str) -> bool:
    no_strings = re.sub(r'"([^"\\]|\\.)*"', '""', args_str)
    no_strings = re.sub(r"'([^'\\]|\\.)*'", "''", no_strings)
    no_comments = re.sub(r'//.*', '', no_strings)
    tokens = re.findall(r'\b[A-Za-z_][A-Za-z0-9_]*\b', no_comments)
    non_primitive = [t for t in tokens if t not in rtc_PRIMITIVE_WORDS]
    return len(non_primitive) > 0

def rtc_crate_tests(root: str, ws: str, crate: str) -> int:
    has_test_func = False
    meaningful_asserts = 0
    for sub in ("src", "tests", "benches"):
        base = os.path.join(root, ws, crate, sub)
        for dirpath, _dirs, files in os.walk(base):
            for f in files:
                if not f.endswith(".rs"):
                    continue
                try:
                    body = open(os.path.join(dirpath, f), encoding="utf-8",
                                errors="replace").read()
                except OSError:
                    continue
                if any(m in body for m in rtc_TEST_MARKERS):
                    has_test_func = True
                for _m_name, args in rtc_extract_assertions(body):
                    if rtc_is_meaningful_assertion(args):
                        meaningful_asserts += 1
    if has_test_func and meaningful_asserts > 0:
        return meaningful_asserts
    return 0

def rtc_crate_lines(root: str, ws: str, crate: str) -> int:
    n = 0
    base = os.path.join(root, ws, crate, "src")
    for dirpath, _dirs, files in os.walk(base):
        for f in files:
            if f.endswith(".rs"):
                try:
                    with open(os.path.join(dirpath, f), encoding="utf-8",
                              errors="replace") as fh:
                        n += sum(1 for _ in fh)
                except OSError:
                    pass
    return n

def rtc_main() -> int:
    root = os.environ.get("MIOS_DRIFT_ROOT") or os.environ.get("MIOS_ROOT") or os.getcwd()
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        rust = (tomllib.load(fh).get("rust") or {})

    registered = rust.get("untested_crates") or {}
    ceiling = rust.get("max_untested_crates")
    viol, untested, seen = [], [], 0

    for ws in rtc_WORKSPACES:
        wsdir = os.path.join(root, ws)
        if not os.path.isdir(wsdir):
            viol.append("workspace %s is missing -- the gate has nothing to inspect" % ws)
            continue
        for crate in sorted(os.listdir(wsdir)):
            if not os.path.isfile(os.path.join(wsdir, crate, "Cargo.toml")):
                continue
            seen += 1
            if rtc_crate_tests(root, ws, crate) == 0:
                untested.append("%s/%s" % (ws, crate))

    if not seen:
        print("no crate was inspected -- an empty scan reports the same green as a"
              " clean one")
        return 1

    for name in untested:
        if name not in registered:
            viol.append("%s ships %d source line(s) and not one test; cargo test"
                        " reports ok for it regardless"
                        % (name, rtc_crate_lines(root, *name.split("/", 1))))
        elif not str(registered[name]).strip():
            viol.append("%s is registered as untested with no reason" % name)

    for name in sorted(registered):
        if name not in untested:
            viol.append("%s is registered as untested but now has tests -- remove"
                        " the entry and lower the ceiling" % name)

    if ceiling is None:
        viol.append("[rust] has no max_untested_crates -- an absent ceiling is a"
                    " broken ratchet, not an open one")
    elif len(untested) > int(ceiling):
        viol.append("untested crates %d > ceiling %d" % (len(untested), ceiling))

    print("\n".join(viol))
    if viol:
        return 1
    print("[check-rust-test-coverage] %d crate(s); %d untested and registered"
          " (ceiling %s)" % (seen, len(untested), ceiling), file=sys.stderr)
    return 0


"""Gate: no schema table is dead (no reader, no writer, not registered)."""

import os
import re
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mios_tracked import GitUnavailable  # noqa: E402

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover -- py<3.11
    import tomli as tomllib  # type: ignore

sc_SCHEMA = "usr/share/mios/postgres/schema-init.sql"
# Doc, generated and CONFIG surfaces MENTION a table without consuming it. A
# .toml in particular declares policy about a table ([security.redact].tables,
# this gate's own register) -- naming it there is not reading or writing it, and
# counting it would let the register satisfy itself.
sc_NON_CONSUMER_SUFFIXES = (".md", ".txt", ".tsv", ".json", ".snap", ".toml", ".negbak", ".bak")
sc_NON_CONSUMER_DIRS = ("/docs/", "usr/share/doc/", "usr/share/mios/reference/", "tasks.jsonl")
# A file GENERATED from mios.toml re-emits whatever the SSOT says -- including
# this gate's own register -- so a table name appearing there is an echo, not a
# consumer. Detected by the marker the renderers stamp, so a new projection is
# excluded automatically.
sc_GENERATED_MARKER = "GENERATED IN FULL from usr/share/mios/mios.toml"

def sc_is_tracked(root: str, rel: str) -> bool:
    """Whether git's INDEX carries rel, which survives the worktree copy going
    away. Raises GitUnavailable when git cannot answer at all."""
    try:
        r = subprocess.run(["git", "-C", root, "ls-files", "--", rel],
                           capture_output=True, text=True)
    except OSError as exc:
        raise GitUnavailable("git could not be run in %s: %s" % (root, exc))
    if r.returncode != 0:
        raise GitUnavailable(
            "git ls-files failed in %s (exit %d): %s"
            % (root, r.returncode, (r.stderr or "").strip() or "no message"))
    return bool(r.stdout.strip())

def sc_declared_tables(root: str) -> list:
    path = os.path.join(root, sc_SCHEMA)
    if not os.path.isfile(path):
        return []
    sql = open(path, encoding="utf-8", errors="replace").read()
    seen, out = set(), []
    for m in re.finditer(r'CREATE TABLE(?:\s+IF NOT EXISTS)?\s+([A-Za-z0-9_."]+)\s*\(',
                         sql, re.I):
        name = m.group(1).strip('"')
        if name not in seen:
            seen.add(name)
            out.append(name)
    return out

# Consumer manifest: `-- consumer: <table> <file>` lines in schema-init.sql. A
# table is live only when its manifest file really addresses it in access shape;
# a bare-name search cannot tell a reader from a word that happens to collide.
sc_CONSUMER_LINE = re.compile(r"^--\s*consumer:\s*(\S+)\s+(\S+)\s*$", re.M)

def sc_manifest(root: str) -> list:
    path = os.path.join(root, sc_SCHEMA)
    if not os.path.isfile(path):
        return []
    sql = open(path, encoding="utf-8", errors="replace").read()
    return sc_CONSUMER_LINE.findall(sql)

def sc_ported_module(root: str, tool: str) -> str:
    """The source of a tool compiled into miosd: the module that registers its name. Empty when none does."""
    import glob
    for path in sorted(glob.glob(os.path.join(root, "src/mios-rs/mios-runtime/src/port/*.rs"))):
        with open(path, encoding="utf-8", errors="replace") as fh:
            if re.search(r'\(\s*"%s",\s*\w+' % re.escape(tool), fh.read()):
                return path
    return ""

def sc_file_addresses(root: str, rel: str, table: str):
    """None when rel is a legitimate, tracked consumer file addressing table in
    SQL position (optional schema qualifier) or as a quoted name; else the reason."""
    if rel == sc_SCHEMA or rel.endswith(sc_NON_CONSUMER_SUFFIXES) \
            or any(d in rel for d in sc_NON_CONSUMER_DIRS):
        return "is a doc/config/schema surface, which mentions a table without consuming it"
    if not sc_is_tracked(root, rel):
        return "is not tracked"
    path = os.path.join(root, rel)
    if os.path.islink(path):
        path = sc_ported_module(root, os.path.basename(rel))
    try:
        with open(path, encoding="utf-8", errors="replace") as fh:
            text = fh.read()
    except OSError:
        return "cannot be read"
    if sc_GENERATED_MARKER in text[:4096]:
        return "is generated from mios.toml, so it only echoes the SSOT"
    short = re.escape(table.split(".")[-1])
    if re.search(r"\b(?:FROM|JOIN|INTO|UPDATE|TABLE)\s+(?:\w+\.)?%s\b" % short, text, re.I) \
            or re.search(r"[\"']%s[\"']" % short, text):
        return None
    return "does not address the table in a SQL keyword position or as a quoted name"

def sc_main() -> int:
    root = os.environ.get("MIOS_DRIFT_ROOT") or os.environ.get("MIOS_ROOT") or "."
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        cfg = tomllib.load(fh)
    reg = (cfg.get("schema") or {}).get("unconsumed") or []
    registered = {}
    for row in reg:
        if isinstance(row, dict) and row.get("table"):
            registered[str(row["table"])] = str(row.get("reason") or "")

    tables = sc_declared_tables(root)
    if not tables:
        # Absent-though-TRACKED is a dropped deliverable, not a partial checkout.
        try:
            dropped = sc_is_tracked(root, sc_SCHEMA)
        except GitUnavailable as exc:
            print("cannot tell whether %s is tracked: %s" % (sc_SCHEMA, exc))
            return 1
        if dropped:
            print("%s is tracked but declares no CREATE TABLE -- the gate's whole "
                  "subject is missing, which is not a pass" % sc_SCHEMA)
            return 1
        print("schema-init.sql declares no tables (partial checkout)")
        return 0

    bad, live_registered = [], set()
    consumers, badrows = {}, set()
    try:
        for t, f in sc_manifest(root):
            if t not in tables:
                bad.append(f"consumer manifest names {t}, which schema-init.sql does not declare")
                continue
            why = sc_file_addresses(root, f, t)
            if why:
                badrows.add(t)
                bad.append(f"consumer manifest: {f} for {t} {why}")
            else:
                consumers.setdefault(t, f)
    except GitUnavailable as exc:
        print("cannot verify consumer manifest: %s" % exc)
        return 1
    for t in tables:
        consumed = t in consumers
        if t in registered:
            if consumed:
                bad.append(f"{t} is in [schema].unconsumed but now HAS a consumer "
                           f"-- remove its entry; the register only shrinks")
            else:
                live_registered.add(t)
        elif not consumed and t not in badrows:
            bad.append(f"{t} has no reader and no writer declared -- add a "
                       f"`-- consumer: {t} <file>` line to schema-init.sql, drop it, "
                       f"or record it in [schema].unconsumed with a reason")
    for t in sorted(set(registered) - set(tables)):
        bad.append(f"[schema].unconsumed names {t}, which schema-init.sql no "
                   f"longer declares -- drop the entry")

    if bad:
        for line in bad:
            print(line)
        return 1
    print(f"every schema table has a consumer "
          f"(tables={len(tables)} registered-unconsumed={len(live_registered)})")
    return 0


"""Makes 49 silent per-file drops observable from one place.

Those gates share this corpus, so a pass means their `except OSError:
continue` handlers are unreachable. See 20cd4fdf.
"""

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mios_tracked import tracked, GitUnavailable  # noqa: E402


def tr_scan(root: str):
    """Returns (missing, unreadable) for source nodes, using image-root link semantics."""
    import re
    mask_path = re.compile(r"(?:^|/)(?:etc|usr/lib)/systemd/(?:system|user)/[^/]+\."
                           r"(?:service|socket|target|timer|path|mount|automount|slice|scope|swap)$")
    missing, unreadable, native_paths = [], [], None
    for rel, mode in tracked_modes(root).items():
        try:
            if any(ord(char) < 32 for char in rel):
                raise ValueError("control character in tracked source path")
            if mode == "120000":
                parent = rooted_resolve(root, os.path.dirname(rel))
                node = parent / os.path.basename(rel)
                if not os.path.lexists(node):
                    raise FileNotFoundError(str(node))
                if not node.is_symlink():
                    raise ValueError("tracked symlink was replaced by a non-link node")
                # A systemd mask declares a disabled unit, not source content
                # borrowed from the host. /dev/null is a kernel ABI node that
                # is materialized at boot, outside the tracked overlay.
                if os.readlink(node) == "/dev/null" and mask_path.search(rel):
                    continue
            try:
                resolved = rooted_resolve(root, rel)
            except FileNotFoundError:
                if mode != "120000":
                    raise
                if native_paths is None:
                    native_paths = native_install_paths(root)
                resolved = rooted_resolve(root, rel, native_paths)
                # Only a declared native output may be absent before the build.
                if "/" + resolved.relative_to(os.path.abspath(root)).as_posix() in native_paths:
                    continue
            if resolved.is_dir() and mode in {"120000", "160000"}:
                with os.scandir(resolved) as entries:
                    next(entries, None)
            else:
                if not resolved.is_file():
                    raise ValueError("tracked source target is not a regular file")
                with open(resolved, "rb") as fh:
                    fh.read(1)
        except FileNotFoundError:
            missing.append(rel)
        except (OSError, ValueError, NativeCatalogError) as exc:
            unreadable.append((rel, str(exc)))
    return missing, unreadable

def tr_main() -> int:
    root = os.environ.get("MIOS_DRIFT_ROOT") or os.getcwd()
    try:
        missing, unreadable = tr_scan(root)
    except GitUnavailable as exc:
        print("check-tracked-readable: %s" % exc, file=sys.stderr)
        return 1

    for rel in missing[:20]:
        print("    tracked but absent from the worktree: %s" % rel, file=sys.stderr)
    for rel, why in unreadable[:20]:
        print("    tracked but unreadable: %s (%s)" % (rel, why), file=sys.stderr)
    total = len(missing) + len(unreadable)
    if total:
        if total > 20:
            print("    ... and %d more" % (total - 20), file=sys.stderr)
        print("%d tracked file(s) cannot be read, so every corpus-scanning gate "
              "silently drops them and still reports clean" % total, file=sys.stderr)
        return 1

    print("[check-tracked-readable] every tracked file is present and readable")
    return 0


"""Shrink-only module-size ratchet for the agent-pipe extraction (check 149)."""

import os
import sys

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover -- py<3.11
    import tomli as tomllib  # type: ignore

ml_PKG = os.path.join("usr", "lib", "mios", "agent-pipe")
# Operator ruling: the ceiling governs SUB-MODULES only -- the packages named by
# [refactor].submodule_roots. The agent-pipe root (server.py, the mios_*.py
# components) holds main modules, where features fold in. Shims are excluded --
# they are ~28 lines of lazy re-export.

def ml_load_policy(root: str) -> tuple:
    """Return (max_lines, {path: recorded_lines}, submodule_roots) from [refactor]."""
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        data = tomllib.load(fh)
    sec = data.get("refactor") or {}
    max_lines = int(sec.get("max_lines") or 800)
    recorded = {}
    for row in sec.get("oversize") or []:
        if isinstance(row, dict) and row.get("path"):
            recorded[str(row["path"])] = int(row.get("lines") or 0)
    roots = [str(r) for r in sec.get("submodule_roots") or []]
    if not roots or any(not r.endswith("/") for r in roots):
        raise SystemExit("[refactor].submodule_roots must list package prefixes ending in '/'")
    return max_lines, recorded, roots

def ml__is_shim(path: str) -> bool:
    """A lazy re-export shim (~28 lines) is not a module worth sizing."""
    try:
        with open(path, encoding="utf-8", errors="replace") as fh:
            return "Re-export shim for" in fh.read(400)
    except OSError:
        return False

def ml__count(path: str) -> int:
    with open(path, "rb") as fh:
        return sum(1 for _ in fh)

def ml_scan(root: str) -> tuple:
    """Return (violations, checked). A violation is a human-readable string."""
    max_lines, recorded, roots = ml_load_policy(root)
    base = os.path.join(root, ml_PKG)
    if not os.path.isdir(base):
        return [], 0
    seen = set()
    bad = []
    checked = 0
    scanned = set()
    walked = []
    for sub in roots:
        top = os.path.normpath(os.path.join(base, sub))
        if not os.path.isdir(top):
            continue
        for dirpath, _dirs, files in os.walk(top):
            walked.append((dirpath, sorted(files)))
    for dirpath, files in walked:
        for fn in files:
            if not fn.endswith(".py") or fn == "__init__.py":
                continue
            full = os.path.join(dirpath, fn)
            if not os.path.isfile(full):
                continue
            rel = os.path.relpath(full, base).replace(os.sep, "/")
            if rel in scanned:
                continue
            scanned.add(rel)
            if ml__is_shim(full):
                continue
            checked += 1
            n = ml__count(full)
            if rel in recorded:
                seen.add(rel)
                if n > recorded[rel]:
                    bad.append(
                        f"{rel} grew to {n} lines, above its recorded "
                        f"{recorded[rel]} -- the oversize register only ratchets DOWN")
                elif n < recorded[rel]:
                    bad.append(
                        f"{rel} is now {n} lines (recorded {recorded[rel]}) -- "
                        f"lower its [refactor].oversize entry to lock the win in")
            elif n > max_lines:
                bad.append(
                    f"{rel} is {n} lines, above the {max_lines}-line limit -- "
                    f"split it; do NOT add it to [refactor].oversize")
    for rel in sorted(set(recorded) - seen):
        bad.append(
            f"[refactor].oversize names a file that no longer exists: {rel}")
    return bad, checked

ml_TREE_ROOTS = ("usr/libexec/mios", "usr/lib/mios", "tools")

def ml__is_python(path: str) -> bool:
    if path.endswith(".py"):
        return True
    try:
        with open(path, "rb") as fh:
            first = fh.readline(200)
    except OSError:
        return False
    return first.startswith(b"#!") and b"python" in first

def ml_tree_scan(root: str) -> tuple:
    """Tree-wide ceiling (task 1724): every python file under ml_TREE_ROOTS, agent-pipe
    excluded (governed by [refactor]). Return (violations, checked)."""
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        data = tomllib.load(fh)
    max_lines = int((data.get("refactor") or {}).get("max_lines") or 800)
    grand = ((data.get("debt") or {}).get("module_ceiling_grandfathered") or {})
    seen, bad, checked = set(), [], 0
    for top in ml_TREE_ROOTS:
        for dirpath, dirs, files in os.walk(os.path.join(root, top)):
            dirs[:] = [d for d in dirs if d not in ("agent-pipe", "vendored", "__pycache__", "target", "node_modules")]
            for fn in files:
                full = os.path.join(dirpath, fn)
                if os.path.islink(full) or not os.path.isfile(full) or not ml__is_python(full):
                    continue
                rel = os.path.relpath(full, root).replace(os.sep, "/")
                checked += 1
                n = ml__count(full)
                if rel in grand:
                    seen.add(rel)
                    if n > int(grand[rel]):
                        bad.append(f"{rel} grew to {n} lines, above its grandfathered {grand[rel]} "
                                   f"-- [debt.module_ceiling_grandfathered] only ratchets DOWN")
                    elif n <= max_lines:
                        bad.append(f"{rel} is now {n} lines, within the {max_lines}-line ceiling "
                                   f"-- delete its [debt.module_ceiling_grandfathered] entry")
                    elif n < int(grand[rel]):
                        bad.append(f"{rel} is now {n} lines (recorded {grand[rel]}) -- "
                                   f"lower its [debt.module_ceiling_grandfathered] entry")
                elif n > max_lines:
                    bad.append(f"{rel} is {n} lines, above the {max_lines}-line ceiling -- "
                               f"split it; do NOT add it to [debt.module_ceiling_grandfathered]")
    for rel in sorted(set(grand) - seen):
        bad.append(f"[debt.module_ceiling_grandfathered] names a file that no longer exists: {rel}")
    return bad, checked

def ml_main() -> int:
    root = os.environ.get("MIOS_DRIFT_ROOT") or os.environ.get("MIOS_ROOT") or "."
    bad, checked = ml_scan(root)
    tbad, tchecked = ml_tree_scan(root)
    bad += tbad
    checked += tchecked
    if bad:
        for line in bad:
            print(line)
        return 1
    max_lines, recorded, _roots = ml_load_policy(root)
    print(f"agent-pipe modules within the size ratchet "
          f"(checked={checked} limit={max_lines} grandfathered={len(recorded)})")
    return 0

_GATES = {"leaked-fixtures": lf_main, "temp-fixture-cleanup": tfc_main, "failure-path-cleanup": lambda: tfc_main(True), "negatives-registered": nr_main, "rust-test-coverage": rtc_main, "schema-consumers": sc_main, "tracked-readable": tr_main, "module-length": ml_main}


def main() -> int:
    # An unknown or missing subcommand must FAIL, never report a clean gate.
    if len(sys.argv) < 2 or sys.argv[1] not in _GATES:
        sys.stderr.write("usage: check-testhygiene.py {%s}\n" % "|".join(sorted(_GATES)))
        return 2
    return _GATES[sys.argv.pop(1)]()


if __name__ == "__main__":
    sys.exit(main())
