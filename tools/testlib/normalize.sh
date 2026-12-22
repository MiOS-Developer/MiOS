#!/usr/bin/env bash
# AI-hint: Shared golden-output normalizer; scrubs $ROOT, timestamps, PIDs and durations so goldens compare byte-identically across runner paths.
# AI-related: usr/share/mios/mios.toml ([testlib.normalize]), tests/test-task-2190-shared-golden-output-normalizer.py
#
# usage:  producer | tools/testlib/normalize.sh [ROOT]     filter stdin to stdout
#         eval "$(tools/testlib/normalize.sh --env)"       canonical env preamble
# ROOT defaults to $MIOS_NORMALIZE_ROOT, then the repository root of this file.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../.." && pwd)"

ssot() {  # ssot <key> <fallback>: SSOT value, else the vendored default
  local v
  v="$(MIOS_DRIFT_ROOT="$repo" "$repo/tools/lib/native.sh" mios-gate read-ssot-key.py "testlib.normalize.$1" 2>/dev/null)" || v="$2"
  printf '%s' "$v"
}

if [ "${1:-}" = "--env" ]; then
  printf 'export LC_ALL=%s\nexport TZ=%s\nexport SOURCE_DATE_EPOCH=%s\n' \
    "$(ssot lc_all C)" "$(ssot tz UTC)" "$(ssot source_date_epoch 1700000000)"
  exit 0
fi

root="${1:-${MIOS_NORMALIZE_ROOT:-$repo}}"
root="${root%/}"
[ -n "$root" ] || { echo "normalize.sh: empty ROOT" >&2; exit 2; }
esc="$(printf '%s' "$root" | sed -e 's/[][\.*^$+?(){}|/]/\\&/g')"

# Order matters: ROOT first, then timestamps, then PIDs, then durations.
LC_ALL=C sed -E \
  -e "s/${esc}([^A-Za-z0-9_.-]|\$)/@ROOT@\1/g" \
  -e 's/[0-9]{4}-[0-9]{2}-[0-9]{2}[T ][0-9]{2}:[0-9]{2}:[0-9]{2}([.,][0-9]+)? ?(Z|[+-][0-9]{4}|[+-][0-9]{2}:[0-9]{2})?/@TS@/g' \
  -e 's/(^|[^0-9.])1[0-9]{9}([^0-9]|$)/\1@TS@\2/g' \
  -e 's/([Pp][Ii][Dd][ =:]+)[0-9]+/\1@PID@/g' \
  -e 's/(\[)[0-9]+(\]:)/\1@PID@\2/g' \
  -e 's/(^|[^A-Za-z0-9_.])[0-9]+(\.[0-9]+)?(ms|us|µs|ns|s)([^A-Za-z0-9_]|$)/\1@DUR@\4/g'
