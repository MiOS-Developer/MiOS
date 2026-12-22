#!/usr/bin/env bash
# AI-hint: Runs a MiOS tool that is compiled into miosd from a source checkout, where usr/libexec/mios/TOOL is a link with no program behind it yet.
# AI-related: src/mios-rs/mios-runtime/src/lib.rs, tools/stage-portal.sh, tools/template-gate.sh, Justfile, automation/98-drift-checks.sh
# usage: tools/lib/miosd.sh TOOL [ARG...]
set -euo pipefail
[[ $# -gt 0 ]] || { echo "usage: $0 TOOL [ARG...]" >&2; exit 2; }
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
target="$root/src/mios-rs/target"
for bin in "${MIOS_MIOSD_BIN:-}" "${MIOS_NATIVE_BIN_DIR:+$MIOS_NATIVE_BIN_DIR/miosd}" \
    "$target"/{release,x86_64-unknown-linux-musl/release,aarch64-unknown-linux-musl/release,debug}/miosd /usr/bin/miosd; do
    # An older miosd does not know every tool, so ask before using it.
    [[ -n "$bin" && -x "$bin" ]] && grep -qxF -- "$1" <("$bin" run 2>/dev/null) || continue
    # Under this checkout's own link name, so a tool that looks for its tree finds this one and not miosd's.
    # A copy of only some folders may lack one of these.
    link="$(find "$root"/usr/{bin,libexec,lib/mios} -name "$1" -type l -print -quit 2>/dev/null || true)"
    [[ -n "$link" ]] || exec "$bin" run "$@"
    shift
    exec -a "$link" "$bin" "$@"
done
echo "$1 needs miosd: cd src/mios-rs && cargo build --release -p miosd" >&2
exit 127
