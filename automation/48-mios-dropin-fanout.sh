#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Shim: fans blade capability drop-ins out through miosd render-dropins (toggle [build.native_render].enable).
# AI-related: src/mios-rs/miosd/src/render_small.rs, usr/share/mios/mios.toml [build.native_render]
set -euo pipefail
# shellcheck source=usr/lib/mios/log.sh
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
_here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Absolute path, never `command -v`: miosd is not on PATH at bake time.
_miosd=""
for _c in "${MIOS_MIOSD_BIN:-}" /usr/libexec/mios/miosd "$_here/../src/mios-rs/target/release/miosd" "$_here/../src/mios-rs/target/debug/miosd"; do
    if [ -n "$_c" ] && [ -x "$_c" ]; then _miosd="$_c"; break; fi
done
[ -n "$_miosd" ] || { mios_err "miosd not found -- cannot run dropins. Build it: cd src/mios-rs && cargo build --release --locked -p miosd"; exit 2; }
_DROPIN_ROOT="$(cd "$_here/.." && pwd)"
if [[ -n "${MIOS_QUADLET_DEPLOY_ROOT:-}" ]]; then
    _DROPIN_ROOT="$MIOS_QUADLET_DEPLOY_ROOT"
elif [[ -z "${MIOS_DROPIN_ROOT:-}" && -n "${CTX:-}" && "$_DROPIN_ROOT" == "$CTX" \
      && "$_DROPIN_ROOT" != "/" && ( -f /run/.containerenv || -n "${container:-}" ) \
      && -w /usr/lib/systemd/system ]]; then
    _DROPIN_ROOT="/"
fi
"$_miosd" render-dropins --root "$_DROPIN_ROOT"
