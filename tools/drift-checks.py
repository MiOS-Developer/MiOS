#!/usr/bin/env python3
# AI-hint: Every drift check whose subject is Python itself: the resolver and alias twins, the served surface, imports and blocking calls of the agent pipe, and the hygiene of the Python tests.
# AI-doc: usr/share/doc/mios/manual/tools.md
# AI-related: automation/98-drift-checks.sh, tools/mios_tracked.py, src/mios-rs/mios-tests/src/repo_checks/check_tools.rs, usr/lib/mios/mios_toml.py, usr/lib/mios/userenv.sh, usr/lib/mios/agent-pipe/mios_surface.py, tools/native/mios-resolver
"""Each subcommand is one check: it prints violations and exits non-zero.

Every other check of the gate is a Rust program (mios-gate, miosd drift-check).
"""
import ast
import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
import tomllib

os.environ.setdefault("MIOS_DRIFT_ROOT", os.path.abspath(os.path.join(os.path.dirname(__file__), "..")))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mios_tracked import GitUnavailable, tracked, walk_tree  # noqa: E402


def _absent(root: str, path: str):
    """None when path (file or directory) is there; else the status to return.
    Absent though TRACKED fails; a root that never had it still skips."""
    if os.path.exists(path):
        return None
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


def check_resolver_differential_parity() -> int:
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
        for dirpath, filenames in walk_tree(d, skip_dotfiles=True, onerror=unlisted):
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


ca_FIELDS = {"prefix", "unless", "need", "fold", "keys", "rename", "starts", "ends", "default", "groups"}
ca_NAME = re.compile(r"MIOS_(?:[A-Z0-9_]|\{\}|\{group\})*\Z")


def ca_rule_errors(label, rule, fold, grouped):
    """Problems in one rule (or one "groups" entry) that would make a declared name unreachable or unusable."""
    out = []
    name_sets = [("default", rule.get("default"))]
    name_sets += [("keys[%s]" % k, v) for k, v in rule.get("keys", {}).items()]
    for field in ("starts", "ends"):
        name_sets += [("%s[%s]" % (field, k), v) for k, v in rule.get(field, ())]
    for where, names in name_sets:
        if not isinstance(names, tuple):
            out.append("%s %s: names must be a tuple, got %r" % (label, where, names))
            continue
        for name in names:
            if not isinstance(name, str) or not ca_NAME.match(name):
                out.append("%s %s: %r is not a MIOS_* identifier template" % (label, where, name))
            elif "{group}" in name and not grouped:
                out.append("%s %s: %r uses {group} outside a \"groups\" rule" % (label, where, name))
    for field in ("keys", "rename", "starts", "ends"):
        entries = rule.get(field, {})
        for key in (entries if isinstance(entries, dict) else [k for k, _ in entries]):
            if key != key.upper() or any(c in key for c in fold):
                out.append("%s %s[%s]: never matches, the looked-up text is upper-cased with %r folded to _"
                           % (label, field, key, fold))
    return out


def ca_table_errors(mod):
    """Every structural defect of COMPAT_ALIAS / COMPAT_ALIAS_EXACT; [] when the table is sound."""
    out = []
    for path, names in mod.COMPAT_ALIAS_EXACT.items():
        out += ca_rule_errors("exact %s" % path, {"default": names}, "", False)
    seen = []
    for index, rule in enumerate(mod.COMPAT_ALIAS):
        label = "rule %d %s" % (index, "|".join(rule.get("prefix", ())) or "?")
        unknown = sorted(set(rule) - ca_FIELDS)
        if unknown:
            out.append("%s: unknown field(s) %s" % (label, ", ".join(unknown)))
        if not rule.get("prefix") or "default" not in rule:
            out.append("%s: needs a non-empty prefix tuple and a default" % label)
            continue
        out += ca_rule_errors(label, rule, rule.get("fold", ".-"), "groups" in rule)
        for group, sub in rule.get("groups", {}).items():
            if group != group.upper() or "-" in group or "default" not in sub:
                out.append("%s group %s: must be the folded service name and carry a default" % (label, group))
                continue
            out += ca_rule_errors("%s group %s" % (label, group), sub, sub.get("fold", ".-"), True)
        for prefix in rule["prefix"]:
            for earlier_label, earlier_prefix, earlier in seen:
                if not prefix.startswith(earlier_prefix):
                    continue
                if any(prefix.startswith(u) or u.startswith(prefix) for u in earlier.get("unless", ())):
                    continue
                need = earlier.get("need")
                if need and prefix[len(earlier_prefix):len(earlier_prefix) + 1] not in tuple(need):
                    continue
                out.append("%s: prefix %r is unreachable, %s already claims it" % (label, prefix, earlier_label))
        seen += [(label, prefix, rule) for prefix in rule["prefix"]]
    return out


def rt_direct_binary(root, built=None):
    """The mios-resolver the third leg runs: the in-tree build, else the
    configured or installed one; None when this host has none."""
    cands = [built] if built else []
    d = os.environ.get("MIOS_NATIVE_BIN_DIR")
    if d:
        cands.append(os.path.join(d, "mios-resolver"))
    cands += ["/usr/libexec/mios/mios-resolver", "/usr/bin/mios-resolver"]
    return next((c for c in cands if c and os.path.isfile(c) and os.access(c, os.X_OK)), None)


def rt_crate_json_exports(binary, root, env):
    """The crate's `--emit json` `exports` map, run under the pinned layer env."""
    out = subprocess.check_output([binary, "--emit", "json", "--root", root], env=env,
                                  stderr=subprocess.DEVNULL, timeout=120).decode("utf-8")
    return {k: str(v) for k, v in json.loads(out)["exports"].items()}


def rt_diff_exports(want, got, ignore, label):
    """Mismatch lines between two export maps; empty and absent are equal."""
    out = []
    for k in sorted(set(want) | set(got)):
        if k in ignore:
            continue
        a, b = want.get(k) or "", got.get(k) or ""
        if a != b:
            out.append(f"[{label}] Var {k}: pure Python {a!r}, crate {b!r}")
    return out


def rt_resolver_tiers(root, env):
    """userenv.sh on its Python fallback, then with each native resolver built in this tree first on PATH."""
    python = {"MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL": "false"}
    tiers = [("userenv.sh Python fallback", {**env, **python, "MIOS_USERENV_SCOPE": "full"}, None)]
    exe = ".exe" if os.name == "nt" else ""
    for label, rel, force_python in (("mios-resolver", "tools/native/target/debug/mios-resolver", False),
                                     ("miosd", "src/mios-rs/target/debug/miosd", True)):
        binary = os.path.join(root, rel + exe)
        if os.path.isfile(binary):
            tiers.append((label, {**env, **python} if force_python else env, binary))
    return tiers


def rt_parse_env_output(output):
    for line in reversed(output.splitlines()):
        try:
            value = json.loads(line)
        except ValueError:
            continue
        if isinstance(value, dict):
            return value
    raise ValueError("userenv.sh did not emit an environment JSON object")


def check_resolver_twin_equivalence():
    root = os.environ["MIOS_DRIFT_ROOT"]

    os.environ["MIOS_VENDOR_TOML"] = os.path.join(root, "usr/share/mios/mios.toml").replace('\\', '/')
    os.environ["MIOS_HOST_TOML"] = os.path.join(root, "etc/mios/mios.toml").replace('\\', '/')
    os.environ["MIOS_USER_TOML"] = os.path.join(root, "nonexistent.toml").replace('\\', '/')
    os.environ["MIOS_VENDOR_TOML_D"] = os.path.join(root, "usr/lib/mios/mios.d").replace('\\', '/')
    os.environ["MIOS_HOST_TOML_D"] = os.path.join(root, "etc/mios/mios.d").replace('\\', '/')
    os.environ["MIOS_USER_TOML_D"] = os.path.join(root, "nonexistent_d").replace('\\', '/')

    lib_path = os.path.abspath(os.path.join(os.path.dirname(__file__), "../usr/lib/mios"))
    sys.path.insert(0, lib_path)
    alt_path = os.path.join(root, "usr/lib/mios")
    if os.name == "nt" and alt_path.startswith("/mnt/c/"):
        alt_path = "C:/" + alt_path[7:]
    sys.path.insert(0, alt_path)
    try:
        import mios_toml
    except ImportError as e:
        print(f"Error: Could not import mios_toml: {e}", file=sys.stderr)
        sys.exit(1)

    # The aliases both tiers are compared on come from one table; a rule that
    # can never match would otherwise pass as two tiers agreeing on its absence.
    alias_errors = ca_table_errors(mios_toml)
    for m in alias_errors:
        print(f"  [resolver-twin] COMPAT-ALIAS {m}", file=sys.stderr)
    if alias_errors:
        sys.exit(1)

    env = os.environ.copy()

    _TIER_VARS = {
        "MIOS_ROOT", "MIOS_TOML", "MIOS_TOML_ROOT",
        "MIOS_VENDOR_TOML", "MIOS_VENDOR_TOML_D",
        "MIOS_HOST_TOML", "MIOS_HOST_TOML_D",
        "MIOS_USER_TOML", "MIOS_USER_TOML_D", "MIOS_PYTHON_BIN",
    }
    for _k in [k for k in env if k.startswith("MIOS_") and k not in _TIER_VARS]:
        env.pop(_k, None)

    env["MSYS_NO_PATHCONV"] = "1"
    env["PYTHONPATH"] = os.path.join(root, "usr/lib/mios").replace('\\', '/') + (os.pathsep + env["PYTHONPATH"] if "PYTHONPATH" in env else "")
    env.pop("MIOS_TOML_RESOLVED", None)

    bash_exe = "bash"
    if os.name == "nt":
        for path in [r"C:\Program Files\Git\bin\bash.exe", r"C:\Program Files\Git\usr\bin\bash.exe"]:
            if os.path.exists(path):
                bash_exe = path
                break

    py_exec = sys.executable.replace('\\', '/')
    if os.name == "nt" and py_exec[1:2] == ":":
        py_exec_msys = "/" + py_exec[0].lower() + py_exec[2:]
    else:
        py_exec_msys = py_exec
    env["MIOS_PYTHON_BIN"] = py_exec_msys

    userenv_script = os.path.join(root, 'usr/lib/mios/userenv.sh').replace('\\', '/')
    py_exec = sys.executable.replace('\\', '/')
    dump = f"source {shlex.quote(userenv_script)} >&2 && {shlex.quote(py_exec)} -c \"import os, json; print(json.dumps({{k: v for k, v in os.environ.items() if k.startswith('MIOS_')}}))\""

    def bash_exports(tier_env):
        cmd = [bash_exe, "-c", dump]
        try:
            out = subprocess.check_output(cmd, env=tier_env, stderr=subprocess.STDOUT).decode("utf-8")
            got = rt_parse_env_output(out)
            got.pop("MIOS_PYTHON_BIN", None)
            return got
        except subprocess.CalledProcessError as e:
            print("Error: userenv.sh execution failed:\n", e.output.decode("utf-8", errors="ignore"), file=sys.stderr)
            sys.exit(1)
        except ValueError as e:
            print(f"Error: {e}", file=sys.stderr)
            sys.exit(1)

    # The reference is pure Python: with mios-resolver on PATH, mios_toml loads
    # its merged tree from the binary, and the gate would partly compare Rust
    # with itself.
    os.environ["MIOS_RESOLVER_NATIVE"] = "0"
    mios_toml.clear_cache()
    pure_exports = mios_toml.emit_exports()
    toml_vars = dict(pure_exports)
    unresolved = set()

    ref_path = os.path.join(root, "usr/share/mios/referenced_names.txt")
    if os.path.isfile(ref_path):
        with open(ref_path, encoding="utf-8") as f:
            unresolved = {name for name in map(str.strip, f) if name and name not in pure_exports}

    loopback = mios_toml.get("pgvector", "listen_loopback")
    if loopback is None:
        loopback = True
    loopback_addr = mios_toml.get("network", "loopback") or "127.0.0.1"
    bind_all_addr = mios_toml.get("network", "bind_all") or "0.0.0.0"
    toml_vars["MIOS_PG_BIND_ADDR"] = loopback_addr if loopback else bind_all_addr

    ignore_vars = {
        "MIOS_VENDOR_TOML", "MIOS_HOST_TOML", "MIOS_USER_TOML",
        "MIOS_VENDOR_TOML_D", "MIOS_HOST_TOML_D", "MIOS_USER_TOML_D",
        "MIOS_DRIFT_ROOT", "MIOS_DRIFT_CHECK_ROOT", "MIOS_DRIFT_CHECK_SOFT",
        "MIOS_TOML_ROOT", "MIOS_ROOT_LIB", "MIOS_CONFIG_DIR", "MIOS_ROOT",
        "MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL", "MIOS_USERENV_SCOPE",
        "MIOS_ENV_MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL",
    } | unresolved

    tiers = rt_resolver_tiers(root, env)

    mismatches = []
    for label, tier_env, binary in tiers:
        with tempfile.TemporaryDirectory(prefix="mios-twin-") as d:
            if binary:
                try:
                    os.symlink(binary, os.path.join(d, os.path.basename(binary)))
                except OSError as e:
                    print(f"  [resolver-twin] {label}: cannot stage {binary} ({e}); tier not compared", file=sys.stderr)
                    continue
                tier_env = dict(tier_env, PATH=d + os.pathsep + tier_env.get("PATH", ""))
            bash_vars = bash_exports(tier_env)
        for k, expected in sorted(toml_vars.items()):
            if k in ignore_vars:
                continue
            actual = bash_vars.get(k)
            if actual != expected:
                if expected == "" and (actual is None or actual == ""):
                    continue
                mismatches.append(f"[{label}] Var {k}: Toml resolved {expected!r}, Bash resolved {actual!r}")
        for k, actual in sorted(bash_vars.items()):
            if k in ignore_vars:
                continue
            if k not in toml_vars:
                mismatches.append(f"[{label}] Unexpected Var {k}: Bash resolved {actual!r}, Toml has no entry")

    # mios_toml.py itself loads mios-resolver's merged tree when the binary is
    # on PATH; its exports must not change with where the tree came from.
    native = next((b for t, _, b in tiers if t == "mios-resolver"), None)
    if native:
        saved_path = os.environ.get("PATH", "")
        with tempfile.TemporaryDirectory(prefix="mios-twin-") as d:
            try:
                os.symlink(native, os.path.join(d, os.path.basename(native)))
                os.environ["PATH"] = d + os.pathsep + saved_path
                os.environ.pop("MIOS_RESOLVER_NATIVE", None)
                mios_toml.clear_cache()
                on_native = mios_toml.emit_exports()
            finally:
                os.environ["PATH"] = saved_path
                os.environ["MIOS_RESOLVER_NATIVE"] = "0"
                mios_toml.clear_cache()
        tiers.append(("mios_toml.py on mios-resolver's tree", None, native))
        for k in sorted(set(pure_exports) | set(on_native)):
            if k not in ignore_vars and pure_exports.get(k) != on_native.get(k):
                mismatches.append(f"[mios_toml.py on mios-resolver's tree] Var {k}: pure Python {pure_exports.get(k)!r}, on the native tree {on_native.get(k)!r}")

    # Third leg: the crate's own `--emit json` against pure Python, with no
    # userenv.sh between them. Absent binary => the two-way python==bash result
    # above stands. crate==python and python==bash together give crate==bash.
    direct = rt_direct_binary(root, native)
    if direct:
        try:
            crate_exp = rt_crate_json_exports(direct, root, env)
        except Exception as e:
            mismatches.append(f"[mios-resolver --emit json] cannot run {direct}: {e}")
        else:
            tiers.append(("mios-resolver --emit json", None, direct))
            mismatches.extend(rt_diff_exports(pure_exports, crate_exp, ignore_vars, "mios-resolver --emit json"))

    if mismatches:
        for m in mismatches:
            print(f"  [resolver-twin] {m}", file=sys.stderr)
        sys.exit(1)

    print(f"SUCCESS: resolvers are equivalent ({', '.join(t[0] for t in tiers)})!")
    sys.exit(0)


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
    root = os.environ["MIOS_DRIFT_ROOT"]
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
        if tfc_MAKER not in s or rel.endswith("drift-checks.py"):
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


def check_temp_fixture_cleanup() -> int:
    return tfc_main()


def check_failure_path_cleanup() -> int:
    return tfc_main(failsafe=True)


def check_alias_derivation_parity() -> int:
    """names.generated.txt is projected from the Rust get_aliases: each SSOT path
    must be in it, with the alias set mios_toml.get_aliases gives."""
    root = os.environ["MIOS_DRIFT_ROOT"]
    sys.path.insert(0, os.path.join(root, "usr/lib/mios"))
    import mios_toml
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        data = tomllib.load(fh)
    registry = {}
    with open(os.path.join(root, "usr/share/mios/names.generated.txt"), encoding="utf-8") as fh:
        for line in fh.read().splitlines():
            cols = line.split("  ")
            if len(cols) >= 2:
                registry[cols[0]] = set(cols[2].split(",")) if len(cols) > 2 and cols[2] else set()
    bad = []
    for path, _ in mios_toml.walk(data):
        want = {a for a in mios_toml.get_aliases(path) if a != mios_toml.canonical_name(path)}
        if path not in registry:
            bad.append(f"{path}: absent from names.generated.txt (python aliases: {sorted(want)})")
        elif registry[path] != want:
            bad.append(f"{path}: registry {sorted(registry[path])} != python get_aliases {sorted(want)}")
    if bad:
        print(f"alias-derivation parity: {len(bad)} path(s) disagree", file=sys.stderr)
        for b in bad[:40]:
            print("  " + b, file=sys.stderr)
        return 1
    print(f"alias derivation parity verified over {len(registry)} registry paths")
    return 0


nb_BLOCKING = {("subprocess", n) for n in ("run", "call", "check_call", "check_output")} | {("time", "sleep"), ("os", "system")}


def nb_offences(node, name, in_async=False):
    """Blocking calls inside an `async def`; a nested plain `def` is not async scope."""
    out = []
    for ch in ast.iter_child_nodes(node):
        if isinstance(ch, (ast.AsyncFunctionDef, ast.FunctionDef, ast.Lambda)):
            out += nb_offences(ch, name, isinstance(ch, ast.AsyncFunctionDef))
            continue
        if in_async and isinstance(ch, ast.Call) and isinstance(ch.func, ast.Attribute) \
                and isinstance(ch.func.value, ast.Name) \
                and (ch.func.value.id, ch.func.attr) in nb_BLOCKING:
            out.append("%s:%d: blocking %s.%s inside async def" % (name, ch.lineno, ch.func.value.id, ch.func.attr))
        out += nb_offences(ch, name, in_async)
    return out


def check_no_blocking_in_async() -> int:
    """The files named after the subcommand, else the agent pipe's server."""
    bad = []
    for f in sys.argv[2:] or ["usr/lib/mios/agent-pipe/server.py"]:
        with open(os.path.join(os.environ["MIOS_DRIFT_ROOT"], f), encoding="utf-8") as fh:
            bad += nb_offences(ast.parse(fh.read()), f)
    if bad:
        print("\n".join(bad))
        return 1
    print("no blocking calls inside async def")
    return 0


def check_pipe_extraction_parity() -> int:
    """No module of mios_pipe imports the server it was extracted from."""
    root = os.environ["MIOS_DRIFT_ROOT"]
    pipe = os.path.join(root, "usr/lib/mios/agent-pipe")
    rc = _absent(root, os.path.join(pipe, "mios_pipe"))
    if rc:
        return rc
    server = os.path.join(pipe, "server.py")
    paths = [server] if os.path.exists(server) else []
    paths += [os.path.join(d, f) for d, files in walk_tree(os.path.join(pipe, "mios_pipe"), skip_dirs=frozenset(), skip_nested_repos=False)
              for f in files if f.endswith(".py")]
    offenders = []
    for path in paths:
        rel = os.path.relpath(path, root)
        try:
            with open(path, encoding="utf-8", errors="ignore") as fh:
                tree = ast.parse(fh.read(), filename=rel)
        except Exception as exc:
            offenders.append(f"{rel}: AST parse error: {exc}")
            continue
        if path == server:
            continue
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                offenders += [f"{rel}:{node.lineno}: import {a.name}" for a in node.names
                              if a.name.split(".")[0] == "server"]
            elif isinstance(node, ast.ImportFrom) and (node.module or "").split(".")[0] == "server":
                offenders.append(f"{rel}:{node.lineno}: from {node.module} import ...")
    for err in offenders:
        sys.stderr.write(f"[pipe-parity-check] ERROR: {err}\n")
    if offenders:
        return 1
    print("[pipe-parity-check] Surface parity and one-way import checks passed clean.")
    return 0


_SUBCOMMAND_NAMES = (
    "alias-derivation-parity", "failure-path-cleanup",
    "no-blocking-in-async", "pipe-extraction-parity", "resolver-differential-parity",
    "resolver-twin-equivalence", "surface-parity", "temp-fixture-cleanup", "test-hermeticity",
)
SUBCOMMANDS = {k: globals()["check_" + k.replace("-", "_")] for k in _SUBCOMMAND_NAMES}


def _run_checked(name):
    """Run one check; a failing check that printed nothing is itself a violation.

    A non-zero exit with no diagnostic reads as a pass in a log. Output is
    captured at the fd level (so child processes count too) and replayed;
    only emptiness is judged, never the wording.
    """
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
