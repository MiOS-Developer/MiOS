#!/usr/bin/env python3
# AI-hint: SSOT var-closure fitness function (drift-check 37). Proves R ⊆ E -- referenced MIOS_* variables are emitted by SSOT (task_2215).
# AI-doc: usr/share/doc/mios/manual/lib.md
"""MIOS_* consumer-closure gate: assert referenced ⊆ emitted."""
from __future__ import annotations
import glob
import importlib.util
import os
import re
import subprocess
import sys

try:
    import tomllib
except ImportError:
    import tomli as tomllib

ROOT = os.environ.get("MIOS_ROOT") or os.path.normpath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))


EMITTER_SUFFIXES = (
    "usr/lib/mios/userenv.sh", "tools/lib/userenv.sh",
    "usr/libexec/mios/system-sync-env.sh",
    "usr/share/mios/names.generated.txt",
    "usr/share/doc/mios/reference/naming-unification.md",
    "automation/lib/globals.sh", "automation/lib/globals.ps1", "automation/lib/paths.sh", "automation/lib/common.sh",
    "tools/render-globals.py", "tools/render-ports.py",
    "usr/share/mios/mios.toml", "Justfile",
)
SOURCED_EMITTERS = ("automation/lib/paths.sh", "automation/lib/common.sh")
# A resolver that exists but cannot be imported yields a SHORTER emitted set, and
# every downstream verdict is computed against it. Record it; main() refuses to
# report on an emitted set it knows is partial.
EMIT_ERRORS: list[str] = []

# An identifier ends on an alphanumeric: a trailing `_`/`__` is an interpolation stem
# (MIOS_PORT_, MIOS_DRIVE__) and never a variable name.
VAR_RE = re.compile(r"MIOS_[A-Z0-9_]*[A-Z0-9](?![A-Za-z0-9_])")
DIRECTIVE_VARS = frozenset({
    "MIOS_APPLY_CLASS", "MIOS_SUBSTRATE", "MIOS_ROOT", "MIOS_VENDOR_TOML",
    "MIOS_HOST_TOML", "MIOS_USER_TOML", "MIOS_VENDOR_TOML_D", "MIOS_HOST_TOML_D",
    "MIOS_USER_TOML_D", "MIOS_CONFIG_DIR", "MIOS_TOML_ROOT", "MIOS_TOML",
})
CONSUMER_GLOBS = ("*.container", "*.service", "*.timer", "*.py", "*.sh", "*.toml",
                  "*.ps1", "*.psm1", "*.yaml", "*.yml", "Justfile", ".env.mios", "*.tmpl")
SCOPE_DEFAULTS = {
    "test_dirs": ["tests", "test", "fixtures"],
    "test_file_globs": ["test_*.py", "*_test.py", "test-*.sh", "*-negatives.sh", "38-ssot-lint.sh"],
    "skip_file_globs": ["*.ps1", "*.psm1"],
}


def scan_scope() -> dict:
    """[drift.var_closure] from the SSOT; built-in defaults when it is absent."""
    scope = {k: list(v) for k, v in SCOPE_DEFAULTS.items()}
    try:
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            cfg = (tomllib.load(fh).get("drift") or {}).get("var_closure") or {}
        for k in scope:
            if isinstance(cfg.get(k), list) and cfg[k]:
                scope[k] = [str(x) for x in cfg[k]]
    except Exception:
        pass
    return scope


_NAME = r"(MIOS_[A-Z0-9_]*[A-Z0-9])(?![A-Za-z0-9_])"
# A Python read that can FAIL without the var: environ["X"] (KeyError). environ.get /
# getenv / _cfg_* readers carry a default or an SSOT fallback and cannot lose a value.
PY_HARD_READ = re.compile(r"environ\s*\[\s*[\"']" + _NAME + r"[\"']\s*\](?!\s*=[^=])")
# A shell/unit expansion: $X or ${X}. ${X:-d} ${X:=d} ${X-d} ${X:+w} carry a default.
SH_READ = re.compile(r"(?<![A-Za-z0-9_])\$\{?" + _NAME + r"(?![A-Za-z0-9_:=+\-])")
SH_READ_BARE_BRACE = re.compile(r"\$\{" + _NAME + r"\}")


SELF_DEFINED = re.compile(
    r"(?<![A-Za-z0-9_$])" + _NAME + r"\+?=|\$\{" + _NAME + r":?[=-]|\b(?:read|local|declare|readonly|typeset|unset)\b[^\n;|&]*?\b" + _NAME)


def self_defined(text: str) -> set[str]:
    """Names the file assigns, defaults with ${X:=} or reads in itself: it supplies its own value."""
    return {g for m in SELF_DEFINED.finditer(text) for g in m.groups() if g}


def hard_reads(line: str, is_python: bool) -> set[str]:
    """MIOS_* names this line reads with no default and no SSOT fallback."""
    if is_python:
        return {m.group(1) for m in PY_HARD_READ.finditer(line)}
    names = {m.group(1) for m in SH_READ.finditer(line)}
    names.update(m.group(1) for m in SH_READ_BARE_BRACE.finditer(line))
    return names


def _env_projection_names(data: dict) -> set[str]:
    """MIOS_* names a tracked .env projection supplies; a consumer that sources
    one gets them without the resolver cascade. Discovered from SSOT."""
    names = set()
    reg = (data.get("laws") or {}).get("projection_registry") or {}
    for surface in reg.get("surfaces") or []:
        if not isinstance(surface, dict):
            continue
        for out in str(surface.get("output", "")).split(","):
            out = out.strip()
            if not out.endswith(".env"):
                continue
            path = os.path.join(ROOT, out)
            if not os.path.isfile(path):
                continue
            with open(path, encoding="utf-8", errors="ignore") as fh:
                for line in fh:
                    m = re.match(r"\s*(?:export\s+)?(MIOS_[A-Z0-9_]+)\s*=", line)
                    if m:
                        names.add(m.group(1))
    return names


def emitted_set() -> set[str]:
    """Collect every exported MIOS_* name via Python SSOT resolver + mios.toml section prefixes."""
    emitted = set()
    EMIT_ERRORS.clear()          # idempotent across repeated calls in one process

    render_script = os.path.join(ROOT, "tools", "render-globals.py")
    if os.path.isfile(render_script):
        try:
            spec = importlib.util.spec_from_file_location("render_globals", render_script)
            rg = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(rg)
            emitted.update(rg.build_exports().keys())
        except Exception as exc:
            EMIT_ERRORS.append("tools/render-globals.py is present but unusable "
                               "(%s: %s)" % (type(exc).__name__, exc))

    toml_path = os.path.join(ROOT, "usr/share/mios/mios.toml")
    if os.path.isfile(toml_path):
        try:
            with open(toml_path, "rb") as fh:
                data = tomllib.load(fh)
            for k in data.keys():
                pref = "MIOS_" + k.upper().replace("-", "_").replace(".", "_") + "_"
                emitted.add(pref)
            emitted.update(_env_projection_names(data))
        except Exception as exc:
            EMIT_ERRORS.append("usr/share/mios/mios.toml is present but unusable "
                               "(%s: %s)" % (type(exc).__name__, exc))

    ue = os.path.join(ROOT, "usr/lib/mios/userenv.sh")
    if os.path.isfile(ue):
        try:
            env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
            env.update(
                MIOS_VENDOR_TOML=toml_path,
                MIOS_HOST_TOML="/dev/null", MIOS_USER_TOML="/dev/null",
                MIOS_VENDOR_TOML_D="/nonexistent", MIOS_HOST_TOML_D="/nonexistent",
                MIOS_USER_TOML_D="/nonexistent"
            )
            out = subprocess.run(["bash", "-c", f". '{ue}'; env"], capture_output=True,
                                 text=True, env=env).stdout
            for line in out.splitlines():
                if line.startswith("MIOS_"):
                    m = VAR_RE.match(line.split("=", 1)[0])
                    if m:
                        emitted.add(m.group(0))
        except Exception:
            pass

    # A sourced bash library that defaults/exports names for its callers is an emitter too.
    for lib in SOURCED_EMITTERS:
        lib_path = os.path.join(ROOT, lib)
        if os.path.isfile(lib_path):
            with open(lib_path, encoding="utf-8", errors="ignore") as fh:
                emitted.update(self_defined(fh.read()))

    return emitted

def referenced_set(emitted: set[str] | None = None) -> dict[str, str]:
    """Every MIOS_* a non-emitter references that the resolver does not emit.

    EMITTER_SUFFIXES alone excludes the emitters; the path-prefix list that used
    to sit beside it excluded the CONSUMERS and took this set to 0 (task_989).
    """
    refs: dict[str, str] = {}
    known_emitted = emitted or set()
    table_prefixes = tuple(e for e in known_emitted if e.endswith("_"))
    scope = scan_scope()

    for dirpath, dirs, files in os.walk(ROOT):
        norm_dir = dirpath.replace("\\", "/")
        # `.git` below ROOT marks a nested checkout: another repo's source.
        nested = dirpath != ROOT and ".git" in dirs + files
        if nested or any(sk in norm_dir for sk in ("/.git", "/.venv", "/node_modules", "/target", "/.claude", "/.agents", "/.gemini", "/.system_generated")):
            dirs[:] = []
            continue
        reldir = os.path.relpath(dirpath, ROOT).replace("\\", "/")
        if any(part in scope["test_dirs"] for part in reldir.split("/")):
            continue                    # B: test/negative sentinels are never emitted
        if reldir.startswith("docs/") and "_design.md" in files:
            continue

        for fn in files:
            if any(glob.fnmatch.fnmatchcase(fn, g) for g in scope["test_file_globs"]):
                continue                # B
            if any(glob.fnmatch.fnmatchcase(fn, g) for g in scope["skip_file_globs"]):
                continue                # D: Windows PowerShell vars, not Linux env keys
            path = os.path.join(dirpath, fn)
            rel = os.path.relpath(path, ROOT).replace("\\", "/")
            if any(rel.endswith(s) for s in EMITTER_SUFFIXES):
                continue
            if not any(glob.fnmatch.fnmatchcase(fn, g) for g in CONSUMER_GLOBS):
                continue
            try:
                is_python = fn.endswith(".py")
                with open(path, encoding="utf-8", errors="ignore") as fh:
                    text = fh.read()
                own = set() if is_python else self_defined(text)
                for n, line in enumerate(text.splitlines(), 1):
                    code_part = line if is_python else line.split("#", 1)[0]
                    if is_python:
                        code_part = code_part.split("#", 1)[0]
                    if not code_part.strip():
                        continue
                    for v in hard_reads(code_part, is_python):
                        if (v in DIRECTIVE_VARS or v in own or v in known_emitted
                                or any(v.startswith(p) for p in table_prefixes)):
                            continue
                        if re.search(rf"(?<![A-Za-z0-9_]){v}\s*=", code_part):  # an assignment TO v is not a reference
                            continue
                        refs.setdefault(v, f"{rel}:{n}")
            except (OSError, UnicodeError):
                continue

    return refs

def main() -> int:
    E = emitted_set()
    R = referenced_set(E)
    if not E:
        print("mios-var-closure: FAIL -- emitter produced 0 vars (resolver broken?)", file=sys.stderr)
        return 2
    if EMIT_ERRORS:
        print("mios-var-closure: FAIL -- the emitted set is PARTIAL, so referenced-subset-of-emitted "
              "cannot be decided:", file=sys.stderr)
        for e in EMIT_ERRORS:
            print("  %s" % e, file=sys.stderr)
        return 2

    # R is already referenced-minus-emitted; re-filtering by E removed nothing.
    print(f"mios-var-closure: emitted={len(E)} referenced-but-unemitted={len(R)}")
    if R:
        print("FAIL -- referenced but NOT emitted (a consumer would lose its var):", file=sys.stderr)
        for v, loc in sorted(R.items()):                # no truncation: a ledger cannot be compared against a sample
            print(f"  {v}  ({loc})", file=sys.stderr)
        return 1

    print("PASS: all referenced MIOS_* variables are emitted by SSOT.")
    return 0

if __name__ == "__main__":
    sys.exit(main())
