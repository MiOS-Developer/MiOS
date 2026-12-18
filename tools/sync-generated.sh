#!/usr/bin/env bash
# AI-hint: Compatibility entry point; the complete ordered pipeline belongs to native mios-gen sync.
# AI-doc: usr/share/doc/mios/manual/tools.md
set -euo pipefail
umask 022
# Capture-environment assertion (task 2438): env-baseline.txt must reflect the
# SSOT, not the capturing shell. Refuse -- never filter -- when any MIOS_*
# variable other than the tool locators below is set. Re-run from a clean
# shell, e.g. `env -i PATH="$PATH" HOME="$HOME" bash tools/sync-generated.sh`,
# or name the override explicitly with MIOS_SYNC_ALLOW_ENV=1 (reported loudly).
_stray=()
while IFS= read -r _n; do
    case "$_n" in
        MIOS_ROOT|MIOS_GEN_BIN|MIOS_NATIVE_BIN_DIR|MIOS_SYNC_ALLOW_ENV) ;;
        *) _stray+=("$_n") ;;
    esac
done < <(compgen -e | grep '^MIOS_' || true)
if ((${#_stray[@]})); then
    if [[ "${MIOS_SYNC_ALLOW_ENV:-}" == 1 ]]; then
        printf '[sync-generated] WARNING: capturing with MIOS_* set (override): %s\n' "${_stray[*]}" >&2
    else
        printf '[sync-generated] ERROR: capture environment is not clean; MIOS_* set: %s\n' "${_stray[*]}" >&2
        printf '[sync-generated] re-run from a clean env (env -i PATH="$PATH" HOME="$HOME" ...) or set MIOS_SYNC_ALLOW_ENV=1\n' >&2
        exit 3
    fi
fi
ROOT="${MIOS_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
_gen="${MIOS_GEN_BIN:-}"
if [[ -n "${MIOS_NATIVE_BIN_DIR:-}" ]]; then
    _suffix=''
    case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) _suffix='.exe';; esac
    _gen="$MIOS_NATIVE_BIN_DIR/mios-gen$_suffix"
elif [[ -z "$_gen" ]]; then
    _gen="$(command -v mios-gen || true)"
fi
if [[ -z "$_gen" || ! -x "$_gen" ]]; then
    printf '[mios-gen sync] required native tool mios-gen is missing; build the SSOT catalog\n' >&2
    exit 1
fi
exec "$_gen" sync --root "$ROOT" "$@"
