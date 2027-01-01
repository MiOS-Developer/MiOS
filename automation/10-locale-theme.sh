#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Shim: applies the global Flatpak overrides through miosd render-locale, then compiles schemas and dconf.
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
[ -n "$_miosd" ] || { mios_err "miosd not found -- cannot run locale. Build it: cd src/mios-rs && cargo build --release --locked -p miosd"; exit 2; }
mios_log "'MiOS' ${MIOS_VERSION:-} locale + dark theme"
mios_log "Flatpak global dark theme + cursor overrides"
"$_miosd" render-locale --toml "$TOML_FILE" --apply

if [ -f /usr/share/glib-2.0/schemas/90-mios.gschema.override ]; then
    glib-compile-schemas /usr/share/glib-2.0/schemas/ || true
fi
export GIO_USE_VFS=local
dconf update || true

# /etc/dconf/profile/user names "system-db:local": compiled databases stay in /etc/dconf/db.
for _db in /etc/dconf/db/*.d; do
    [ -d "$_db" ] || continue
    _db="$(basename "$_db" .d)"
    [ ! -f "/etc/dconf/db/$_db" ] || rm -f -- "/usr/share/dconf/db/$_db" 2>/dev/null || true
done
mios_ok "System Flatpak overrides, gschema overrides, dconf update applied"
