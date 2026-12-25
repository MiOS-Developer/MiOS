#!/usr/bin/env bash
# AI-hint: Golden-master runner: executes one migration target against scratch data with logging stubs first on PATH. Usage: run.sh <oscap-gate|enroll-mok|clevis-luks-gen|cosign-policy> [args...]. Refuses to run with the real system root as its tree or scratch.
# AI-related: tests/cli.rs, tests/data
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
root="$(cd "$here/../../../.." && pwd -P)"
[ "$root" != "/" ] && [ -f "$root/AGENTS.md" ] || { echo "run.sh: refusing: tree is not a repo checkout" >&2; exit 97; }
scratch="$(mktemp -d "${TMPDIR:-/var/tmp}/mios-golden.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT
[ "$(cd "$scratch" && pwd -P)" != "/" ] || exit 97
target="${1:?target}"; shift
# The built program (first match), or the program that hosts it under its own name; never a silent skip.
native() {
  local name dir
  for name in "$@"; do
    for dir in "${MIOS_NATIVE_BIN_DIR:-}" "$root"/{tools/native,src/mios-rs}/target/{,x86_64-unknown-linux-musl/,aarch64-unknown-linux-musl/}{release,debug} /usr/libexec/mios /usr/bin; do
      [ -n "$dir" ] && [ -x "$dir/$name" ] || continue
      mkdir -p "$scratch/bin"; ln -s "$dir/$name" "$scratch/bin/$1"; return 0
    done
  done
  echo "run.sh: $1 is not built (set MIOS_NATIVE_BIN_DIR)" >&2; exit 99
}
cd "$here/data"   # fixture arguments are relative to tests/data
export MIOS_GOLDEN_SCRATCH="$scratch" MIOS_GOLDEN_DATA="$here/data" HOME="$scratch/home"
mkdir -p "$HOME"
case "$target" in
  oscap-gate)       native mios-oscap-gate mios-gate; exec "$scratch/bin/mios-oscap-gate" "$@" ;;
  clevis-luks-gen)  exec bash "$root/usr/libexec/mios/mios-clevis-luks-gen" "$@" ;;
  enroll-mok)       # stubs for mokutil/openssl first on PATH; log dir inside scratch
    native mios-mok miosd
    export MIOS_VENDOR_TOML="$root/usr/share/mios/mios.toml" PATH="$here/data/stubs:$scratch/bin:$PATH" MIOS_MOK_LOG_DIR="$scratch/log"
    export MIOS_GOLDEN_CASE="${1:?case}"; shift
    exec bash "$root/automation/enroll-mok.sh" --key mok.der "$@" ;;
  cosign-policy)    # read-only check of the checkout's committed policy against its SSOT
    native mios-gen
    MIOS_ROOT="$root" exec "$scratch/bin/mios-gen" cosign-policy "$@" ;;
  *) echo "run.sh: unknown target $target" >&2; exit 98 ;;
esac
