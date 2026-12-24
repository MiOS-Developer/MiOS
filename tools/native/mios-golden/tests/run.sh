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
cd "$here/data"   # fixture arguments are relative to tests/data
export MIOS_GOLDEN_SCRATCH="$scratch" MIOS_GOLDEN_DATA="$here/data" HOME="$scratch/home"
mkdir -p "$HOME"
case "$target" in
  oscap-gate)       exec python3 "$root/usr/libexec/mios/mios-oscap-gate" "$@" ;;
  clevis-luks-gen)  exec bash "$root/usr/libexec/mios/mios-clevis-luks-gen" "$@" ;;
  enroll-mok)       # stubs for mokutil/openssl and this checkout's mios-mok first on PATH; log dir inside scratch
    miosd="${MIOS_MIOSD_BIN:-$root/src/mios-rs/target/debug/miosd}"
    [ -x "$miosd" ] || miosd=/usr/bin/miosd
    [ -x "$miosd" ] || { echo "run.sh: miosd not found (set MIOS_MIOSD_BIN)" >&2; exit 99; }
    mkdir "$scratch/bin"
    ln -s "$miosd" "$scratch/bin/mios-mok"
    export PATH="$here/data/stubs:$scratch/bin:$PATH" MIOS_ROOT="$root" MIOS_MOK_LOG_DIR="$scratch/log"
    export MIOS_GOLDEN_CASE="${1:?case}"; shift
    exec bash "$root/automation/enroll-mok.sh" "$@" --key mok.der ;;
  cosign-policy)    # read-only check of the checkout's committed policy against its SSOT
    gen="${MIOS_GEN_BIN:-/usr/libexec/mios/mios-gen}"
    [ -x "$gen" ] || { echo "run.sh: mios-gen not found (set MIOS_GEN_BIN)" >&2; exit 99; }
    MIOS_ROOT="$root" exec "$gen" cosign-policy "$@" ;;
  *) echo "run.sh: unknown target $target" >&2; exit 98 ;;
esac
