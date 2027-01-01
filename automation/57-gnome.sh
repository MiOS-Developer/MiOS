#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Installs the core GNOME 50 desktop environment, including GDM, Wayland portals, and theme consistency for GTK/Qt, while configurin...
# AI-doc: usr/share/doc/mios/manual/automation.md
# mios_pinned_asset sets the mios_pin_* variables.
# shellcheck disable=SC2154
set -euo pipefail
# The log helper is resolved in checkout and installed layouts.
# shellcheck disable=SC1090
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
source "$(dirname "$0")/lib/common.sh"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/lib/packages.sh"

mios_log "Install GNOME 50 packages from mios.toml [packages.gnome]"
install_packages "gnome"

install_packages_optional "gnome-core-apps"
if [[ -n "${MIOS_DELTA_FROM:-}" ]]; then
    mios_install_desktop_apps
fi

mios_log "Localsearch/tracker indexing disabled via static autostart override files in the usr/share/xdg/autostart/ overlay"

mios_log "Qt theming provided by the usr/lib/environment.d/50-mios.conf overlay"

mios_log "Install Bibata-Modern-Classic cursor"

# [build.pins.bibata]: the newest release, proven by GitHub's digest; when that is
# the pinned release, by the pinned sha256 (the vendored copy, offline). An empty
# upstream answer bakes the pin by name; an integrity mismatch aborts (exit 3).
# The upstream tarball's files are uid 1000; as root, plain tar would keep that owner on /usr.
# shellcheck source=automation/lib/upstream-latest.sh
source "${SCRIPT_DIR}/lib/upstream-latest.sh"
BIBATA_DIR="/usr/share/icons/Bibata-Modern-Classic"
_bibata_dl="$(mktemp -d)"
mios_pinned_asset bibata latest "$_bibata_dl" Bibata \
    || die "Bibata: no verified Bibata-Modern-Classic.tar.xz (see the MIOS-PIN error above)"
mkdir -p /usr/share/icons
tar -xf "$mios_pin_file" -C /usr/share/icons/ --no-same-owner \
    || die "Bibata: ${mios_pin_file##*/} ${mios_pin_version} did not extract"
rm -rf -- "$_bibata_dl"
[ -d "$BIBATA_DIR/cursors" ] || die "Bibata: ${mios_pin_version} carries no Bibata-Modern-Classic/cursors"
# --no-same-owner above drops the archive's recorded owner; anything else not root's in /usr is refused.
if [ -n "$(find "$BIBATA_DIR" \( ! -uid 0 -o ! -gid 0 \) -print -quit)" ]; then
    die "Bibata: $BIBATA_DIR has entries not owned by root:root"
fi
mios_record_resolved Bibata-Modern-Classic "v${mios_pin_version}" \
    "${mios_pin_url} (${mios_pin_source})" "$mios_pin_sha"
mios_ok "Bibata cursor installed: $(find "$BIBATA_DIR/cursors/" -mindepth 1 -maxdepth 1 | wc -l) cursors"

# The "default" theme is what the compositor and every client without a cursor setting of its own load. libXcursor owns
# the file that names it (Inherits=Adwaita), so update-alternatives refuses to link over it. Replace only the managed
# entry: writing through an existing alternatives/custom-theme link would truncate the selected theme's own file.
(
    _default_cursor_dir=/usr/share/icons/default
    [ ! -L "$_default_cursor_dir" ] || die "Default cursor directory is a link; preserve its selected theme"
    install -d -m 0755 "$_default_cursor_dir"
    _cursor_tmp="$(mktemp "$_default_cursor_dir/.mios-index.XXXXXX")"
    trap 'rm -f -- "$_cursor_tmp"' EXIT
    printf '[Icon Theme]\nName=Default\nComment=MiOS default cursor\nInherits=%s\n' "${BIBATA_DIR##*/}" > "$_cursor_tmp"
    chmod 0644 "$_cursor_tmp"
    if [ ! -L "$_default_cursor_dir/index.theme" ] && cmp -s -- "$_cursor_tmp" "$_default_cursor_dir/index.theme"; then
        : # An identical rerun preserves the installed inode and metadata.
    else
        mv -Tf -- "$_cursor_tmp" "$_default_cursor_dir/index.theme"
    fi
)
mios_ok "Default cursor theme: ${BIBATA_DIR##*/}"

mkdir -p /usr/share/cursors/xorg-x11
ln -sf /usr/share/icons/Bibata-Modern-Classic /usr/share/cursors/xorg-x11/Bibata-Modern-Classic 2>/dev/null || true

chmod -R a+rX "$BIBATA_DIR" 2>/dev/null || true

mios_log "Install Phosh mobile session"
install_packages_optional "phosh"
chmod +x /usr/local/bin/phosh-session-wrapper 2>/dev/null || true
mios_log "Configure Flatpak remotes"
if command -v flatpak &>/dev/null; then
    if [[ "${MIOS_ONLINE_BUILD:-0}" == "1" ]]; then
        flatpak remote-add --system --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo || true
        flatpak remote-add --system --if-not-exists flathub-beta https://flathub.org/beta-repo/flathub-beta.flatpakrepo || true
        flatpak remote-add --system --if-not-exists gnome-nightly https://nightly.gnome.org/gnome-nightly.flatpakrepo 2>/dev/null || true
    else
        mios_log "Offline build: skipping flatpak remote-add, assuming OCI baked archives"
    fi
    flatpak remote-modify --system --disable fedora 2>/dev/null || true
else
    mios_warn "Flatpak binary not found, skipping remote configuration"
fi

mios_log "Flatpaks installed on first boot"

mios_log "Project GTK palette, font and cursor defaults from layered SSOT"
/usr/libexec/mios/mios-theme-render --gtk --config-root /etc/skel/.config

mios_log "Name the power modes in GNOME Settings after the MiOS power profiles"
/usr/libexec/mios/mios-settings-names

exit 0
