#!/usr/bin/env bash
# AI-hint: Runs a program built from this source checkout (mios-gate, mios-gen, miosd), newest build first, else the installed one.
# AI-related: tools/lib/miosd.sh, Justfile, automation/98-drift-checks.sh, src/mios-rs/mios-gate/src/main.rs, tools/native/mios-gen
# usage: tools/lib/native.sh PROGRAM [ARG...]
set -euo pipefail
[[ $# -gt 0 ]] || { echo "usage: $0 PROGRAM [ARG...]" >&2; exit 2; }
program="$1"
shift
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
if [[ -n "${MIOS_NATIVE_BIN_DIR:-}" && -x "$MIOS_NATIVE_BIN_DIR/$program" ]]; then
    exec "$MIOS_NATIVE_BIN_DIR/$program" "$@"
fi
newest=""
for bin in "$root"/{src/mios-rs,tools/native}/target/{,x86_64-unknown-linux-musl/,aarch64-unknown-linux-musl/}{release,debug}/"$program"; do
    [[ -x "$bin" ]] && [[ -z "$newest" || "$bin" -nt "$newest" ]] && newest="$bin"
done
for bin in "$newest" "/usr/libexec/mios/$program" "/usr/bin/$program"; do
    [[ -n "$bin" && -x "$bin" ]] && exec "$bin" "$@"
done
echo "$program is not built: cargo build --release -p $program in src/mios-rs or tools/native" >&2
exit 127
