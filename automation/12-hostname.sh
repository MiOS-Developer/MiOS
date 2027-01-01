#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Shim: writes hostname.default through miosd render-hostname (toggle [build.native_render].enable).
# AI-related: src/mios-rs/miosd/src/render_small.rs, usr/share/mios/mios.toml [build.native_render]
set -euo pipefail
# shellcheck source=usr/lib/mios/log.sh
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
_here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TOML_FILE="${MIOS_TOML:-/usr/share/mios/mios.toml}"
# Absolute path, never `command -v`: miosd is not on PATH at bake time.
_miosd=""
for _c in "${MIOS_MIOSD_BIN:-}" /usr/libexec/mios/miosd "$_here/../src/mios-rs/target/release/miosd" "$_here/../src/mios-rs/target/debug/miosd"; do
    if [ -n "$_c" ] && [ -x "$_c" ]; then _miosd="$_c"; break; fi
done
[ -n "$_miosd" ] || { mios_err "miosd not found -- cannot run hostname. Build it: cd src/mios-rs && cargo build --release --locked -p miosd"; exit 2; }
source "$_here/lib/common.sh"
mios_log "Set default hostname template"
install -d -m 0755 "${MIOS_USR_DIR}"
"$_miosd" render-hostname --hostname "${MIOS_IDENTITY_HOSTNAME:-mios}" --out "${MIOS_USR_DIR}/hostname.default" --toml "$TOML_FILE"
mios_ok "hostname.default rendered via miosd"
