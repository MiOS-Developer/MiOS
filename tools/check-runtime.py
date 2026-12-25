#!/usr/bin/env python3
# AI-hint: Resolver twin gate: userenv.sh, mios_toml.py and mios-resolver export the same MIOS_* names and values, and the COMPAT_ALIAS table they are compared on is well formed. Run as `check-runtime.py resolver-twin`.
# AI-doc: usr/share/doc/mios/manual/tools.md
# AI-related: usr/lib/mios/mios_toml.py, usr/lib/mios/userenv.sh, automation/98-drift-checks.sh
"""Gate: every tier of the SSOT resolver exports the same environment."""
from __future__ import annotations

import json
import os
import re
import shlex
import subprocess
import sys
import tempfile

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


def rt_main():
    root = os.environ.get("MIOS_DRIFT_ROOT")
    if not root:
        root = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))

    os.environ["MIOS_VENDOR_TOML"] = os.path.join(root, "usr/share/mios/mios.toml").replace('\\', '/')
    os.environ["MIOS_HOST_TOML"] = os.path.join(root, "etc/mios/mios.toml").replace('\\', '/')
    os.environ["MIOS_USER_TOML"] = os.path.join(root, "nonexistent.toml").replace('\\', '/')
    os.environ["MIOS_VENDOR_TOML_D"] = os.path.join(root, "usr/lib/mios/mios.d").replace('\\', '/')
    os.environ["MIOS_HOST_TOML_D"] = os.path.join(root, "etc/mios/mios.d").replace('\\', '/')
    os.environ["MIOS_USER_TOML_D"] = os.path.join(root, "nonexistent_d").replace('\\', '/')

    lib_path = os.path.abspath(os.path.join(os.path.dirname(__file__), "../usr/lib/mios"))
    sys.path.insert(0, lib_path)
    if root:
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
    dump = f"source {shlex.quote(userenv_script)} && {shlex.quote(py_exec)} -c \"import os, json; print(json.dumps({{k: v for k, v in os.environ.items() if k.startswith('MIOS_')}}))\""

    def bash_exports(tier_env):
        cmd = [bash_exe, "-c", dump]
        try:
            out = subprocess.check_output(cmd, env=tier_env, stderr=subprocess.STDOUT).decode("utf-8")
            print(f"BASH OUTPUT: {out}", file=sys.stderr)
            got = json.loads(out)
            got.pop("MIOS_PYTHON_BIN", None)
            return got
        except subprocess.CalledProcessError as e:
            print("Error: userenv.sh execution failed:\n", e.output.decode("utf-8", errors="ignore"), file=sys.stderr)
            sys.exit(1)
        except json.JSONDecodeError as e:
            print(f"Error: Failed to parse env JSON: {e}\nOutput was:\n{out}", file=sys.stderr)
            sys.exit(1)

    # The reference is pure Python: with mios-resolver on PATH, mios_toml loads
    # its merged tree from the binary, and the gate would partly compare Rust
    # with itself.
    os.environ["MIOS_RESOLVER_NATIVE"] = "0"
    mios_toml.clear_cache()
    exports_map = mios_toml.emit_exports()
    pure_exports = dict(exports_map)

    ref_path = os.path.join(root, "usr/share/mios/referenced_names.txt")
    if os.path.isfile(ref_path):
        try:
            with open(ref_path, "r", encoding="utf-8") as f:
                for line in f:
                    v = line.strip()
                    if v and v not in exports_map:
                        exports_map[v] = ""
        except Exception:
            pass

    toml_vars = exports_map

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
        "MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL",
        "MIOS_ENV_MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL",
    }

    # userenv.sh resolves through the first tier it finds: mios-resolver, then
    # miosd, then mios_toml.py. Whatever this PATH offers is one run; each
    # native resolver built in this tree is forced first in a run of its own,
    # so CI (which has neither installed) still compares Rust with Python.
    exe = ".exe" if os.name == "nt" else ""
    tiers = [("default", env, None)]
    for label, rel, skip_tier1 in (("mios-resolver", "tools/native/target/debug/mios-resolver", False),
                                   ("miosd", "src/mios-rs/target/debug/miosd", True)):
        binary = os.path.join(root, rel + exe)
        if not os.path.isfile(binary):
            continue
        tier_env = dict(env)
        if skip_tier1:
            tier_env["MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL"] = "false"
        tiers.append((label, tier_env, binary))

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


def main() -> int:
    # An unknown or missing subcommand must FAIL, never report a clean gate.
    if sys.argv[1:2] != ["resolver-twin"]:
        sys.stderr.write("usage: check-runtime.py resolver-twin\n")
        return 2
    return rt_main()


if __name__ == "__main__":
    sys.exit(main())
