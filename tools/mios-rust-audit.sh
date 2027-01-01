#!/usr/bin/env bash
# AI-hint: fast RustSec advisory gate over the committed Cargo.lock files.
# AI-doc: usr/share/mios/mios.toml, args, lockfiles, DB cache).
# AI-related: tools/native/deny.toml, task_2163
# Usage: tools/mios-rust-audit.sh [--print]   (--print lists the commands, runs nothing)
set -euo pipefail
root="${MIOS_RUST_AUDIT_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
toml="${MIOS_RUST_AUDIT_TOML:-$root/usr/share/mios/mios.toml}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
get() { "$here/lib/native.sh" mios-toml-get --from "$toml" "$1" "ci.rust_audit.$2"; }
version="$(get --value tool_version)"; words="$(get --lines args)"; files="$(get --lines lockfiles)"
read -r -a args <<<"${words//$'\n'/ }"; mapfile -t locks <<<"$files"
cargo_bin="${MIOS_CARGO:-cargo}"

# Task 1708: verify tools/native is consolidated into one Cargo workspace with
# a single committed Cargo.lock, locked metadata, and deny.toml policy.
_check_native_workspace() {
  local ws="$root/tools/native"
  [[ -f "$ws/Cargo.toml" && -f "$ws/Cargo.lock" ]] \
    || { echo "mios-rust-audit: tools/native must have Cargo.toml and committed Cargo.lock (task_1708)" >&2; return 1; }
  [[ -f "$ws/deny.toml" ]] \
    || { echo "mios-rust-audit: tools/native/deny.toml is missing (task_1708)" >&2; return 1; }
  local stray
  stray="$(find "$ws" -mindepth 2 -maxdepth 3 -name "Cargo.lock" 2>/dev/null || true)"
  if [[ -n "$stray" ]]; then
    printf 'mios-rust-audit: stray member Cargo.lock under tools/native (must use single workspace lock):\n%s\n' "$stray" >&2
    return 1
  fi
  "$cargo_bin" metadata --manifest-path "$ws/Cargo.toml" --locked --no-deps --format-version 1 >/dev/null \
    || { echo "mios-rust-audit: tools/native Cargo.lock is out of sync with workspace Cargo.toml" >&2; return 1; }
  if "$cargo_bin" deny --version >/dev/null 2>&1; then
    "$cargo_bin" deny --manifest-path "$ws/Cargo.toml" check \
      || { echo "mios-rust-audit: cargo deny check failed for tools/native" >&2; return 1; }
  fi
}

if [[ "${1:-}" != "--print" ]]; then
  _check_native_workspace || exit 1
fi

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
