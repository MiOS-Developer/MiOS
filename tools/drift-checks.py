#!/usr/bin/env python3
# AI-hint: The drift checks whose subject is Python itself: resolver parity, served surface and test hermeticity.
# AI-related: automation/98-drift-checks.sh, tools/mios_tracked.py, src/mios-rs/mios-tests/src/repo_checks/check_tools.rs, usr/lib/mios/mios_toml.py, usr/lib/mios/agent-pipe/mios_surface.py, tools/native/mios-resolver
# AI-functions: check_resolver_differential_parity, check_surface_parity, check_test_hermeticity
"""Each subcommand is one check: it prints violations and exits non-zero.

Every other check of the gate is a Rust program (mios-gate, miosd drift-check).
"""
import sys
import os

os.environ.setdefault("MIOS_DRIFT_ROOT", os.path.abspath(os.path.join(os.path.dirname(__file__), "..")))


def _absent(root: str, path: str):
    """None when path (file or directory) is there; else the status to return.
    Absent though TRACKED fails; a root that never had it still skips."""
    if os.path.exists(path):
        return None
    import subprocess
    rel = os.path.relpath(path, root).replace(os.sep, "/")
    if not os.path.exists(os.path.join(root, ".git")):
        return 0                      # not a checkout of this repo at all
    try:
        p = subprocess.run(["git", "-C", root, "ls-files", "--", rel],
                           capture_output=True, text=True)
    except OSError as exc:
        sys.stderr.write("    cannot tell whether %s is tracked: git could not "
                         "be run in %s: %s\n" % (rel, root, exc))
        return 1
    if p.returncode != 0:
        sys.stderr.write("    cannot tell whether %s is tracked: git ls-files "
                         "exit %d: %s\n" % (rel, p.returncode,
                                            (p.stderr or "").strip() or "no message"))
        return 1
    if not p.stdout.strip():
        return 0
    sys.stderr.write("    %s is tracked but missing from the worktree -- the "
                     "subject of this check is gone, which is not a pass\n" % rel)
    return 1


def _scan(root: str, *paths: str):
    """Subjects that are there; a tracked one that is gone exits 1, not 0."""
    seen = [(p, _absent(root, p)) for p in paths]
    for p, rc in seen:
        if rc: raise SystemExit(rc)
    return [p for p, rc in seen if rc is None]


def _walk_tree(start: str, **kw):
    """Sanctioned filesystem-walk enumerator backed by mios_tracked.walk_tree."""
    tools_dir = os.path.dirname(os.path.abspath(__file__))
    if tools_dir not in sys.path:
        sys.path.insert(0, tools_dir)
    from mios_tracked import walk_tree
    return walk_tree(start, **kw)


def check_resolver_differential_parity() -> int:
    import os, sys, subprocess
    import tomllib

    root = os.environ.get("MIOS_DRIFT_ROOT", ".")
    _toml_data = tomllib.load(open(os.path.join(root, "usr/share/mios/mios.toml"), "rb"))
    resolver_bin = None
    catalog = os.environ.get("MIOS_NATIVE_BIN_DIR")
    if catalog:
        resolver_bin = os.path.join(catalog, "mios-resolver" + (".exe" if sys.platform == "win32" else ""))
        if not os.path.isfile(resolver_bin) or not os.access(resolver_bin, os.X_OK):
            print(f"    configured resolver is missing or not executable: {resolver_bin}", file=sys.stderr)
            sys.exit(1)

    for cand in ([] if catalog else [os.path.join(root, "tools/native/target", p, "mios-resolver" + x)
                 for p in ("debug", "release") for x in ("", ".exe")] + [
                 "/usr/libexec/mios/mios-resolver", "/usr/bin/mios-resolver"]):
        if os.path.isfile(cand):
            resolver_bin = cand
            break

    if not resolver_bin:
        print("    mios-resolver is not built, so the Python/Rust resolvers were "
              "never compared. Build it: "
              "cd tools/native && cargo build -p mios-resolver", file=sys.stderr)
        sys.exit(1)

    # Both twins resolve the SAME tiers: the root's vendor file and drop-ins,
    # no host or user overlay, so the comparison depends on the tree alone.
    tiers = {"MIOS_TOML_ROOT": root,
             "MIOS_VENDOR_TOML": os.path.join(root, "usr/share/mios/mios.toml"),
             "MIOS_HOST_TOML": "/nonexistent/mios-host.toml",
             "MIOS_USER_TOML": "/nonexistent/mios-user.toml"}
    os.environ.update(tiers)
    _mt_dir = os.path.join(root, "usr", "lib", "mios")
    if _mt_dir not in sys.path:
        sys.path.insert(0, _mt_dir)
    import mios_toml as _mios_toml

    # The Python twin is mios_toml.emit_exports over a merge it performs ITSELF.
    # load_merged() with no layers hands the merge to mios-resolver whenever one
    # is on PATH, and the check would then measure the Rust resolver against
    # itself. emit_exports also resolves ${MIOS_*} cross-references, which is the
    # baked form --emit=json prints.
    py_exports = _mios_toml.emit_exports(
        _mios_toml.load_merged(layers=_mios_toml.layer_paths()))

    try:
        res = subprocess.run([resolver_bin, "--emit=json"], capture_output=True, text=True,
                             check=True, env=dict(os.environ, **tiers))
        import json
        rs_exports = (_j := json.loads(res.stdout)).get("exports", _j)  # emit_json wraps: {merged, exports}
    except Exception as exc:
        print(f"    mios-resolver --emit=json execution failed: {exc}", file=sys.stderr)
        sys.exit(1)
    if not py_exports or not rs_exports:
        print(f"    a resolver emitted nothing (python {len(py_exports)}, rust "
              f"{len(rs_exports)}) -- an empty comparison is not parity", file=sys.stderr)
        sys.exit(1)

    _rc = _toml_data.get("resolver") or {}; ceil_div = _rc.get("max_key_divergence")
    diff_keys = set(py_exports) ^ set(rs_exports)
    if ceil_div is None or len(diff_keys) > int(ceil_div):
        print(f"    key divergence {len(diff_keys)} vs ceiling {ceil_div}: {sorted(diff_keys)[:10]}", file=sys.stderr)
        sys.exit(1)

    mismatches = []
    for k in sorted(set(py_exports) & set(rs_exports)):
        v_py = str(py_exports[k])
        v_rs = str(rs_exports[k])
        if v_py != v_rs:
            mismatches.append(f"{k}: py='{v_py}' vs rs='{v_rs}'")

    ceil_val = _rc.get("max_value_divergence")
    if ceil_val is None or len(mismatches) > int(ceil_val):
        print(f"    value divergence {len(mismatches)} vs ceiling {ceil_val}:", file=sys.stderr)
        for m in mismatches[:10]:
            print(f"      {m}", file=sys.stderr)
        sys.exit(1)
    print(f"    resolver divergence: {len(diff_keys)}/{ceil_div} keys, {len(mismatches)}/{ceil_val} values (shrink-only)", file=sys.stderr)

    print("    mios-resolver --emit=json matches Python SSOT render 100%")
    sys.exit(0)


def check_surface_parity() -> int:
    import os, sys, json
    root = os.environ.get("MIOS_DRIFT_ROOT", ".")
    sys.path.insert(0, os.path.join(root, "usr/lib/mios/agent-pipe"))
    _rc = _absent(root, os.path.join(root, "usr/lib/mios/agent-pipe/mios_surface.py"))
    if _rc is not None:
        return _rc
    try:
        import mios_surface as surf
    except Exception as e:
        sys.stderr.write("    mios_surface is present but did not import (%s), so the "
                         "served surface was never projected\n" % e)
        return 1
    server = os.path.join(root, "usr/lib/mios/agent-pipe/server.py")
    out = os.path.join(root, "usr/share/mios/ai/v1/surface.generated.json")
    # server.py is tracked too: absent, it is the subject going missing.
    _rc = _absent(root, server)
    if _rc is not None:
        return _rc
    try:
        gen = surf.project_package(server)
    except Exception as e:
        sys.stderr.write(f"    surface projection failed: {e}\n")
        return 1
    try:
        with open(out, encoding="utf-8") as fh:
            committed = json.load(fh)
    except (OSError, ValueError) as e:
        sys.stderr.write(f"    committed surface golden unreadable ({out}): {e}\n")
        return 1
    diffs = surf.diff_surface(gen, committed)
    for d in diffs[:40]:
        sys.stderr.write("    " + d + "\n")
    if len(diffs) > 40:
        sys.stderr.write(f"    ... and {len(diffs) - 40} more\n")
    return 1 if diffs else 0


def check_test_hermeticity() -> int:
    import ast, os, sys, re

    root = os.environ.get("MIOS_DRIFT_ROOT", ".")
    search_dirs = [
        os.path.join(root, "usr/lib/mios/agent-pipe"),
        os.path.join(root, "tests"),
    ]

    # A live resource is a CALL that opens one. A reference is not: an offline
    # test that replaces socket.socket to block egress, or patch("urllib...")
    # naming the function as a string, touches no network.
    live_calls = {
        "psycopg.connect", "psycopg2.connect",
        "requests.get", "requests.post", "requests.put", "requests.delete",
        "requests.patch", "requests.head", "requests.request",
        "urllib.request.urlopen", "urllib.request.build_opener",
        "http.client.HTTPConnection", "http.client.HTTPSConnection",
        "socket.socket", "socket.create_connection",
    }
    loopback = {"127.0.0.1", "::1", "localhost"}
    patterns = [
        re.compile(r"\bpsycopg\.connect\b"),
        re.compile(r"\brequests\.(get|post|put|delete)\b"),
        re.compile(r"\bsocket\.socket\b"),
        re.compile(r"\burllib\.request\b"),
        re.compile(r"\bhttp\.client\b"),
    ]
    guard_re = re.compile(r"(SkipTest|skipUnless|skipIf|setUpModule|@unittest\.skip|MIOS_" + r"TEST_LIVE|MIOS_" + r"TEST_DB)")
    # An explicit opt-in read of a live-tier env switch, as a string literal.
    live_opt_in = re.compile(r"MIOS_" + r"LIVE_[A-Z_]+")

    def dotted(node, aliases):
        parts = []
        while isinstance(node, ast.Attribute):
            parts.append(node.attr)
            node = node.value
        if not isinstance(node, ast.Name):
            return None
        parts.append(aliases.get(node.id, node.id))
        return ".".join(reversed(parts))

    def is_loopback_addr(node):
        return (isinstance(node, ast.Tuple) and node.elts
                and isinstance(node.elts[0], ast.Constant)
                and node.elts[0].value in loopback)

    def live_sites(tree):
        aliases = {}
        for n in ast.walk(tree):
            if isinstance(n, ast.Import):
                for a in n.names:
                    if a.asname:
                        aliases[a.asname] = a.name
            elif isinstance(n, ast.ImportFrom) and n.module and not n.level:
                for a in n.names:
                    aliases[a.asname or a.name] = n.module + "." + a.name
        # Names a test binds to a loopback address: a private fixture listener.
        loopback_names = set()
        for n in ast.walk(tree):
            if (isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute)
                    and n.func.attr == "bind" and isinstance(n.func.value, ast.Name)
                    and n.args and is_loopback_addr(n.args[0])):
                loopback_names.add(n.func.value.id)
        fixture_calls = set()
        for n in ast.walk(tree):
            if isinstance(n, ast.With):
                for item in n.items:
                    if isinstance(item.optional_vars, ast.Name) and item.optional_vars.id in loopback_names:
                        fixture_calls.add(id(item.context_expr))
            elif isinstance(n, ast.Assign):
                if any(isinstance(t, ast.Name) and t.id in loopback_names for t in n.targets):
                    fixture_calls.add(id(n.value))
        # A test that skips itself is guarded, and only that test: not the function around it.
        skipping, functions = set(), (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)
        for f in ast.walk(tree):
            own = list(ast.iter_child_nodes(f)) if isinstance(f, functions) else []
            for n in own:
                own.extend(() if isinstance(n, functions) else ast.iter_child_nodes(n))
            if any(isinstance(n, ast.Call) and dotted(n.func, {}) == "self.skipTest" for n in own):
                skipping.update(map(id, ast.walk(f)))
        sites = []
        for n in ast.walk(tree):
            if not isinstance(n, ast.Call):
                continue
            name = dotted(n.func, aliases)
            if name not in live_calls or id(n) in fixture_calls or id(n) in skipping:
                continue
            if name == "socket.socket":
                family = n.args[0] if n.args else next(
                    (k.value for k in n.keywords if k.arg == "family"), None)
                if family is not None and dotted(family, aliases) in ("socket.AF_UNIX", "AF_UNIX"):
                    continue    # a private AF_UNIX fixture, not the network
            if name == "socket.create_connection" and n.args and is_loopback_addr(n.args[0]):
                continue
            if (name.startswith("http.client.") and n.args and isinstance(n.args[0], ast.Constant)
                    and n.args[0].value in loopback):
                continue
            sites.append((n.lineno, name))
        return sites

    def guarded(content, tree):
        if guard_re.search(content):
            return True
        return tree is not None and any(
            isinstance(n, ast.Constant) and isinstance(n.value, str) and live_opt_in.fullmatch(n.value)
            for n in ast.walk(tree))

    bad = []

    # os.listdir reached only the top level, so a suite in a tests/ subdirectory
    # was never read -- agent-pipe keeps two of its own down there.
    for d in _scan(root, *search_dirs):
        unlisted = lambda exc: bad.append(f"{exc.filename} cannot be listed, so nothing in it was checked: {exc}")
        for dirpath, filenames in _walk_tree(d, skip_dotfiles=True, onerror=unlisted):
            for f in filenames:
                if (f.startswith("test_") or f.startswith("test-") or f.endswith("_test.py")) and f.endswith(".py"):
                    path = os.path.join(dirpath, f)
                    rel = os.path.relpath(path, root).replace("\\", "/")
                    try:
                        with open(path, "r", encoding="utf-8", errors="ignore") as fh:
                            content = fh.read()
                    except OSError as exc:
                        bad.append(f"{rel} cannot be read, so nothing in it was checked: {exc}")
                        continue
                    try:
                        tree = ast.parse(content, filename=rel)
                    except (SyntaxError, ValueError):
                        tree = None    # unparseable: fall back to the textual scan
                    if tree is not None:
                        sites = live_sites(tree)
                    else:
                        sites = [(0, p.pattern) for p in patterns if p.search(content)][:1]
                    if sites and not guarded(content, tree):
                        line, name = sites[0]
                        bad.append(f"{rel}:{line} calls live network/DB resource ({name}) without a SkipTest/guard sentinel")

    if bad:
        for b in bad:
            sys.stderr.write(f"    [hermeticity-drift] {b}\n")
        return 1

    return 0


_SUBCOMMAND_NAMES = (
    "resolver-differential-parity", "surface-parity", "test-hermeticity",
)
SUBCOMMANDS = {k: globals()["check_" + k.replace("-", "_")] for k in _SUBCOMMAND_NAMES}


def _run_checked(name):
    """Run one check; a failing check that printed nothing is itself a violation.

    A non-zero exit with no diagnostic reads as a pass in a log. Output is
    captured at the fd level (so child processes count too) and replayed;
    only emptiness is judged, never the wording.
    """
    import tempfile
    sys.stdout.flush(); sys.stderr.flush()
    saved = (os.dup(1), os.dup(2))
    outs = (tempfile.TemporaryFile(), tempfile.TemporaryFile())
    os.dup2(outs[0].fileno(), 1); os.dup2(outs[1].fileno(), 2)
    try:
        try:
            rc = SUBCOMMANDS[name]() or 0
        except SystemExit as e:
            rc = e.code if e.code is not None else 0
            if isinstance(rc, str):
                print(rc, file=sys.stderr); rc = 1
        except BaseException:
            import traceback; traceback.print_exc(); rc = 1
        sys.stdout.flush(); sys.stderr.flush()
    finally:
        os.dup2(saved[0], 1); os.dup2(saved[1], 2)
        os.close(saved[0]); os.close(saved[1])
    data = []
    for f, fd in zip(outs, (1, 2)):
        f.seek(0); b = f.read(); f.close(); data.append(b)
        while b:
            b = b[os.write(fd, b):]
    if rc != 0 and not any(b.strip() for b in data):
        print("[%s] VIOLATION: check exited %s and printed no diagnostic -- a failing "
              "check must say what is wrong" % (name, rc))
        return rc if isinstance(rc, int) else 1
    return rc if isinstance(rc, int) else 1


if __name__ == "__main__":
    if len(sys.argv) < 2 or sys.argv[1] not in SUBCOMMANDS:
        print("usage: drift-checks.py {%s}" % "|".join(sorted(SUBCOMMANDS)),
              file=sys.stderr)
        raise SystemExit(2)
    raise SystemExit(_run_checked(sys.argv[1]))
