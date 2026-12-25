#!/usr/bin/env bash
# AI-hint: `just template-gate` -- runs the template toolchain in strangler-fig order (compile, scaffold every registered type, conformance, parity) and refuses a python producer's deletion before its Rust replacement is byte-parity green.
# AI-related: usr/share/mios/mios.toml, Justfile, usr/libexec/mios/mios-new, usr/libexec/mios/check-template-conformance, tools/native/mios-template-compile
# AI-functions: cfg, find_bin, producer_present, guard, stage_compile, stage_scaffold, stage_conform, stage_parity
#
# usage: template-gate.sh [--root DIR] [--guard-only]
# Config: [template_gate] in <root>/usr/share/mios/mios.toml (stages, producers).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GUARD_ONLY=0
while [ $# -gt 0 ]; do
    case "$1" in
        --root) ROOT="$(cd "${2:?--root needs a directory}" && pwd)"; shift 2 ;;
        --guard-only) GUARD_ONLY=1; shift ;;
        *) echo "template-gate: unknown argument: $1" >&2; exit 2 ;;
    esac
done
TOML="$ROOT/usr/share/mios/mios.toml"
[ -f "$TOML" ] || { echo "[template-gate] FAIL: $TOML not found" >&2; exit 1; }

# cfg <what>: print the [template_gate] value. stages/types one per line,
# producers as "path<TAB>parity".
cfg() {
    python3 -I - "$TOML" "$1" <<'PY'
import sys, tomllib
d = tomllib.load(open(sys.argv[1], "rb"))
g = d.get("template_gate", {})
w = sys.argv[2]
if w == "stages":
    print("\n".join(g.get("stages", [])))
elif w == "probe":
    print(g.get("scaffold_probe_name", "gate-probe"))
elif w == "producers":
    for p in g.get("producers", []):
        print(p["path"] + "\t" + p.get("parity", ""))
elif w == "types":
    for k, v in sorted(d.get("templates", {}).items()):
        if isinstance(v, dict) and v.get("scaffold") is True:
            print(k)
PY
}

# find_bin NAME: the newest build of this checkout, else the installed program (the order of tools/lib/native.sh).
find_bin() {
    local n="$1" c newest="" d="${MIOS_NATIVE_BIN_DIR:-}"
    [ -n "$d" ] && [ -x "$d/$n" ] && { printf '%s' "$d/$n"; return 0; }
    for c in "$ROOT"/{tools/native,src/mios-rs}/target/{,x86_64-unknown-linux-musl/,aarch64-unknown-linux-musl/}{release,debug}/"$n" \
             "${CARGO_TARGET_DIR:+$CARGO_TARGET_DIR/release/$n}" "${CARGO_TARGET_DIR:+$CARGO_TARGET_DIR/debug/$n}"; do
        [ -n "$c" ] && [ -x "$c" ] && { [ -z "$newest" ] || [ "$c" -nt "$newest" ]; } && newest="$c"
    done
    [ -n "$newest" ] && { printf '%s' "$newest"; return 0; }
    command -v "$n" 2>/dev/null
}

# A name that git keeps as a link to miosd has a Rust replacement; the Python producer behind it is gone.
producer_present() {
    [ -e "$1" ] && [ "$(basename "$(readlink "$1" 2>/dev/null)")" != miosd ]
}

# Guard: a listed producer may be absent only while its parity command is green.
# A parity test that skipped exits 0 without proving anything, so it is not green.
guard() {
    local path parity bin cmd out fails=0 green=" "
    while IFS=$'\t' read -r path parity; do
        [ -n "$path" ] || continue
        if producer_present "$ROOT/$path"; then
            echo "[template-gate]   producer present: $path"
            continue
        fi
        if [ -z "$parity" ]; then
            echo "[template-gate] FAIL: $path is deleted but has no golden byte-parity command (a Rust replacement is not proven)" >&2
            fails=$((fails + 1)); continue
        fi
        bin="$(find_bin "${parity%% *}")" || bin=""
        if [ -z "$bin" ]; then
            echo "[template-gate] FAIL: $path is deleted and its replacement '${parity%% *}' is not built" >&2
            fails=$((fails + 1)); continue
        fi
        cmd="${parity#* }"; cmd="${cmd//\{root\}/$ROOT}"
        # shellcheck disable=SC2086
        if [[ "$green" == *" $parity;"* ]]; then
            echo "[template-gate]   producer retired with green parity: $path"
        elif out="$("$bin" $cmd 2>&1 </dev/null)"; then
            if grep -qE '(^|[^[:alnum:]_])(SKIP|skipped=[1-9]|[1-9][0-9]* skipped)' <<<"$out"; then
                echo "[template-gate] FAIL: $path is deleted and its parity command skipped, which proves nothing: $parity" >&2
                fails=$((fails + 1)); continue
            fi
            green+=" $parity;"
            echo "[template-gate]   producer retired with green parity: $path"
        else
            echo "[template-gate] FAIL: $path is deleted and its parity command is not green: $parity" >&2
            fails=$((fails + 1))
        fi
    done < <(cfg producers)
    [ "$fails" -eq 0 ]
}

stage_compile() {
    local bin; bin="$(find_bin mios-template-compile)" || { echo "[template-gate] FAIL: mios-template-compile is not built (cd tools/native && cargo build -p mios-template-compile)" >&2; return 1; }
    "$bin" --root "$ROOT" --check
}

stage_scaffold() {
    local scratch probe t fails=0 count=0
    scratch="$(mktemp -d "${TMPDIR:-/var/tmp}/mios-template-gate.XXXXXX")"
    trap 'rm -rf "$scratch"' RETURN
    probe="$(cfg probe)"
    while read -r t; do
        [ -n "$t" ] || continue
        count=$((count + 1))
        if ! MIOS_DRIFT_CHECK_ROOT="$scratch" MIOS_TEMPLATES_DIR="$ROOT/usr/share/mios/templates" MIOS_MIOSD="" \
            "$ROOT/tools/lib/miosd.sh" mios-new "$t" "$probe" -o "$scratch/$t/$probe" >/dev/null 2>&1; then
            echo "[template-gate] FAIL: scaffold of registered type '$t' failed" >&2
            fails=$((fails + 1))
        elif [ -z "$(find "$scratch/$t" -type f -size +0 2>/dev/null | head -1)" ]; then
            echo "[template-gate] FAIL: scaffold of '$t' produced no content" >&2
            fails=$((fails + 1))
        fi
    done < <(cfg types)
    [ "$count" -gt 0 ] || { echo "[template-gate] FAIL: no registered scaffold types" >&2; return 1; }
    echo "[template-gate]   scaffolded $count registered types, $fails failed"
    [ "$fails" -eq 0 ]
}

stage_conform() {
    MIOS_STRICT="${MIOS_STRICT:-0}" MIOS_THEME_ROOT="$ROOT" MIOS_TOML_ROOT="$ROOT" \
        "$ROOT/tools/lib/miosd.sh" check-template-conformance --root "$ROOT"
}

# Cross-repo parity: the same compile check over the bootstrap checkout.
stage_parity() {
    local b="${MIOS_BOOTSTRAP_ROOT:-}" bin
    if [ -z "$b" ] || [ ! -d "$b/usr/share/mios/templates" ]; then
        echo "[template-gate]   SKIP cross-repo parity: set MIOS_BOOTSTRAP_ROOT to a mios-bootstrap checkout"
        return 0
    fi
    bin="$(find_bin mios-template-compile)" || { echo "[template-gate] FAIL: mios-template-compile is not built" >&2; return 1; }
    "$bin" --root "$b" --check
}

if [ "$GUARD_ONLY" -eq 1 ]; then
    echo "[template-gate] guard"; guard; exit $?
fi
echo "[template-gate] guard"
guard
while read -r s; do
    [ -n "$s" ] || continue
    echo "[template-gate] stage: $s"
    case "$s" in
        compile|scaffold|conform|parity) "stage_$s" || { echo "[template-gate] FAIL at stage: $s" >&2; exit 1; } ;;
        *) echo "[template-gate] FAIL: unknown stage '$s'" >&2; exit 1 ;;
    esac
done < <(cfg stages)
echo "[template-gate] all stages passed"
