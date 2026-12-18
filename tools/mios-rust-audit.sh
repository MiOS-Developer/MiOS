#!/usr/bin/env bash
# AI-hint: fast RustSec advisory gate over the committed Cargo.lock files.
# AI-doc: usr/share/mios/mios.toml [ci.rust_audit] is the SSOT (tool pin, args, lockfiles, DB cache).
# AI-related: tools/native/deny.toml (slow licence/ban scan), task_2163
# Usage: tools/mios-rust-audit.sh [--print]   (--print lists the commands, runs nothing)
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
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
for lock in "${locks[@]}"; do
  [[ -f "$root/$lock" ]] || { echo "mios-rust-audit: missing $lock" >&2; exit 2; }
  cmd=("$cargo_bin" audit "${args[@]}" --file "$root/$lock")
  if [[ "${1:-}" == "--print" ]]; then printf '%s\n' "${cmd[*]}"; continue; fi
  "${cmd[@]}" || rc=1
done
exit "$rc"
