#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Installs and configures virtualization (KVM/QEMU/Libvirt), container runtimes (Podman/Buildah), Cockpit management, and CrowdSec se...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck disable=SC1090  # log.sh resolves at runtime: build ctx or installed
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/lib/packages.sh"
source "${SCRIPT_DIR}/lib/common.sh"
source "${SCRIPT_DIR}/lib/mios-toml-scalar.sh"
source "${SCRIPT_DIR}/lib/upstream-latest.sh"

mios_log "Install KVM/QEMU/Libvirt"
install_packages "virt"

mios_log "Install container runtime + self-build tools"
install_packages "containers"

install_packages "self-build"

mios_log "Install build toolchain"
install_packages "build-toolchain"

mios_log "Install Cockpit"
install_packages_strict "cockpit"

mios_log "Install boot + update management tools"
install_packages "boot"

mios_log "Install CrowdSec"
install_packages "security"

if [ -d /etc/crowdsec ]; then

    if [ -f /etc/crowdsec/config.yaml ]; then
        sed -i 's/^online_client:/# online_client:/' /etc/crowdsec/config.yaml 2>/dev/null || true
    fi
    mios_ok "CrowdSec sovereign/offline mode configured"
fi

mios_log "Install mDNS/DNS-SD discovery"
install_packages "network-discovery"

mios_log "Install Windows interop tools"
install_packages "wintools"

mios_log "Install gaming packages"
GAMING_PKGS=$(get_packages "gaming")
if [[ -n "$GAMING_PKGS" ]]; then
    ($DNF_BIN "${DNF_SETOPT[@]}" install -y "${DNF_OPTS[@]}" --skip-unavailable --exclude=udev-joystick-blacklist-rm $GAMING_PKGS) || {
        mios_warn "Some gaming packages failed to install"
    }
fi

# One transaction each: a package that cannot be installed must not hold back the other sections.
mios_log "Install Steam, Wine and the game tools"
install_packages "steam"

mios_log "Install the document tools (mios-docgen)"
install_packages "docgen"

mios_log "Install UPS support"
install_packages "nut"

mios_log "Install guest agents"
install_packages "guests"

mios_log "Install storage packages"
install_packages "storage"

mios_log "Install HA stack"
install_packages "ha"

mios_log "Install CLI utilities"
install_packages "utils"

mios_log "Install Waydroid"
install_packages "android"

mios_log "Install pinned VirtIO-Win ISO"
VIRTIO_URL="$(mios_toml_scalar "build.pins.virtio_win.assets.noarch" "url")"
[[ -n "$VIRTIO_URL" ]] || VIRTIO_URL="$(mios_toml_scalar "build.pins.virtio_win" "url")"
VIRTIO_SHA256="$(mios_toml_scalar "build.pins.virtio_win.assets.noarch" "sha256")"
[[ -n "$VIRTIO_SHA256" ]] || VIRTIO_SHA256="$(mios_toml_scalar "build.pins.virtio_win" "sha256")"
VIRTIO_SHA256="${VIRTIO_SHA256,,}"
VIRTIO_VENDORED="$(mios_toml_scalar "build.pins.virtio_win.assets.noarch" "vendored")"
[[ -n "$VIRTIO_VENDORED" ]] || VIRTIO_VENDORED="$(mios_toml_scalar "build.pins.virtio_win" "vendored")"

[[ -n "$VIRTIO_URL" && "$VIRTIO_URL" == https://* ]] \
    || die "MIOS-PIN-MISSING: [build.pins.virtio_win] requires a pinned https:// url in mios.toml"
[[ "$VIRTIO_URL" != */latest-virtio/* ]] \
    || die "MIOS-PIN-MISSING: [build.pins.virtio_win].url must be a pinned release URL, not latest-virtio"
[[ "$VIRTIO_SHA256" =~ ^[0-9a-f]{64}$ ]] \
    || die "MIOS-PIN-MISSING: [build.pins.virtio_win] requires a valid 64-hex sha256 in mios.toml"

VIRTIO_DEST="${MIOS_SHARE_DIR}/virtio/virtio-win.iso"
mkdir -p "${MIOS_SHARE_DIR}/virtio"
if [[ -n "$VIRTIO_VENDORED" && -f "$VIRTIO_VENDORED" ]]; then
    VIRTIO_GOT="$(sha256sum "$VIRTIO_VENDORED" | awk '{print $1}')"
    [[ "$VIRTIO_GOT" == "$VIRTIO_SHA256" ]] \
        || mios_ul_integrity_fail "virtio-win.iso: vendored ${VIRTIO_VENDORED} sha256 ${VIRTIO_GOT} != [build.pins.virtio_win] ${VIRTIO_SHA256}"
    cp -f -- "$VIRTIO_VENDORED" "$VIRTIO_DEST"
    mios_ok "VirtIO-Win ISO verified from vendored copy (${VIRTIO_GOT:0:16}...)"
else
    VIRTIO_TMP="${VIRTIO_DEST}.tmp.$$"
    rm -f -- "$VIRTIO_TMP"
    mios_fetch_verified "$VIRTIO_URL" "$VIRTIO_TMP" "$VIRTIO_SHA256" "virtio-win.iso" || {
        rc=$?
        rm -f -- "$VIRTIO_TMP"
        exit "$rc"
    }
    mv -f -- "$VIRTIO_TMP" "$VIRTIO_DEST"
    mios_ok "VirtIO-Win ISO fetched and verified (${VIRTIO_SHA256:0:16}...)"
fi

mios_ok "Virtualization stack ready"

mkdir -p /etc/mios
/usr/libexec/mios/mios-metal-vfio-gen > /etc/mios/metal-vfio.env
mios_ok "Materialized metal-vfio.env"

/usr/libexec/mios/mios-metal-mesh-gen > /etc/mios/metal-mesh.env
mios_ok "Materialized metal-mesh.env"
