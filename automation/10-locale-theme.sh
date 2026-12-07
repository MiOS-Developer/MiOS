#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Lets every Flatpak app see the shared look and compiles the dconf and GSettings defaults of the desktop.
# AI-related: mios-flatpak-init
set -euo pipefail
# shellcheck source=usr/lib/mios/log.sh
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

mios_log "'MiOS' ${MIOS_VERSION:-} locale + dark theme"

mios_skip "/etc/skel/.bashrc via usr/share/skel overlay"

mios_skip "GTK3 theme via etc/gtk-3.0/settings.ini overlay"

mios_skip "GTK4 theme via etc/gtk-4.0/settings.ini overlay"

mios_skip "toolkit env vars via etc/environment.d/ overlay"

mios_log "Flatpak: programs in a sandbox see the shared look"
# GTK_THEME replaces the look of modern GNOME apps and ADW_DEBUG_COLOR_SCHEME pins dark or light. The other variables are
# in var/lib/flatpak/overrides/global and follow mios.toml at every start (mios-flatpak-init).
flatpak override --system --unset-env=GTK_THEME --unset-env=ADW_DEBUG_COLOR_SCHEME 2>/dev/null || true
for _place in xdg-config/gtk-3.0 xdg-config/gtk-4.0 xdg-config/kdeglobals xdg-data/icons xdg-data/themes; do
    flatpak override --system --filesystem="$_place:ro" 2>/dev/null || true
done

if [ -f /usr/share/glib-2.0/schemas/90-mios.gschema.override ]; then
    mios_log "GSchema overrides compile"
    glib-compile-schemas /usr/share/glib-2.0/schemas/ || true
    mios_ok "GSchema overrides compiled"
fi

export GIO_USE_VFS=local
dconf update || true

# /etc/dconf/profile/user names "system-db:local", which dconf opens as /etc/dconf/db/local and nowhere else: the
# compiled databases stay there. A copy under /usr/share/dconf/db is one this stage used to move away; nothing reads it.
for _db in /etc/dconf/db/*.d; do
    [ -d "$_db" ] || continue
    _db="$(basename "$_db" .d)"
    [ ! -f "/etc/dconf/db/$_db" ] || rm -f -- "/usr/share/dconf/db/$_db" 2>/dev/null || true
done

mios_ok "System Flatpak overrides, 90-mios.gschema.override, dconf update applied"
