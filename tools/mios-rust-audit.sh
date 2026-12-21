#!/usr/bin/env bash
# AI-hint: fast RustSec advisory gate over the committed Cargo.lock files.
# AI-doc: usr/share/mios/mios.toml [ci.rust_audit] is the SSOT (tool pin, args, lockfiles, DB cache).
# AI-related: tools/native/deny.toml (slow licence/ban scan), task_2163
# Usage: tools/mios-rust-audit.sh [--print]   (--print lists the commands, runs nothing)
set -euo pipefail
root="${MIOS_RUST_AUDIT_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
toml="${MIOS_RUST_AUDIT_TOML:-$root/usr/share/mios/mios.toml}"
mapfile -t cfg < <(python3 -I - "$toml" <<'PY'
import sys, tomllib
t = tomllib.load(open(sys.argv[1], "rb"))["ci"]["rust_audit"]
print(t["tool_version"]); print(" ".join(t["args"]))
for f in t["lockfiles"]: print(f)
PY
)
version="${cfg[0]}"; read -r -a args <<<"${cfg[1]}"; locks=("${cfg[@]:2}")
cargo_bin="${MIOS_CARGO:-cargo}"
if [[ "${1:-}" != "--print" ]] && ! "$cargo_bin" audit --version 2>/dev/null | grep -q " ${version}\$"; then
  "$cargo_bin" install --locked "cargo-audit@${version}"
fi
rc=0
db_fetch_failure() {
  local output="$1"
  grep -Eiq '(advisory[ -]database|advisory-db|rustsec).*(fetch|update|clone|download|network|could not|unavailable|failed)|(fetch|update|clone|download|network|could not|unavailable|failed).*(advisory[ -]database|advisory-db|rustsec)' <<<"$output" \
    && ! grep -Eiq 'RUSTSEC-[0-9]{4}-[0-9]+|vulnerabilit(y|ies)' <<<"$output"
}
for lock in "${locks[@]}"; do
  [[ -f "$root/$lock" ]] || { echo "mios-rust-audit: missing $lock" >&2; exit 2; }
  cmd=("$cargo_bin" audit "${args[@]}" --file "$root/$lock")
  if [[ "${1:-}" == "--print" ]]; then printf '%s\n' "${cmd[*]}"; continue; fi
  if output="$("${cmd[@]}" 2>&1)"; then
    [[ -z "$output" ]] || printf '%s\n' "$output"
  elif db_fetch_failure "$output"; then
    printf 'mios-rust-audit: WARNING: advisory database fetch failed for %s; audit skipped: %s\n' \
      "$lock" "$(tr '\n' ' ' <<<"$output" | sed 's/[[:space:]]\+/ /g' | cut -c 1-500)" >&2
  else
    printf '%s\n' "$output" >&2
    rc=1
  fi
done
exit "$rc"
