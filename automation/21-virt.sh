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

# App sections are installed by the desktop delta, never by the Core virt phase.
if _in_build_profile gaming || _in_build_profile steam || _in_build_profile docgen || _in_build_profile android; then
    mios_install_desktop_apps
fi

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

mios_log "Install pinned VirtIO-Win ISO"
virtio_artifact_value() {
    MIOS_TOML_ROOT="${MIOS_TOML_ROOT:-$_mios_ul_src}" \
        "${MIOS_TOML_GET:-$_mios_ul_src/usr/libexec/mios/mios-toml-get}" --vendor build.artifacts.virtio_win "$1"
}
VIRTIO_URL="$(virtio_artifact_value url)" || die "Missing VirtIO-Win ISO URL"
VIRTIO_SHA256="$(virtio_artifact_value sha256)" || die "Missing VirtIO-Win ISO digest"
VIRTIO_SHA256="${VIRTIO_SHA256,,}"
VIRTIO_VENDORED="$(virtio_artifact_value vendored 2>/dev/null || true)"

[[ "$VIRTIO_URL" =~ ^https://[^[:space:]/]+/[^[:space:]]+$ ]] \
    || die "MIOS-PIN-MISSING: [build.artifacts.virtio_win] requires a pinned https:// url with authority and path in mios.toml"
VIRTIO_URL_LC="${VIRTIO_URL,,}"
[[ "$VIRTIO_URL_LC" != */latest-virtio/* \
    && "$VIRTIO_URL_LC" != */stable-virtio/* \
    && "$VIRTIO_URL_LC" != */archive-virtio/latest* \
    && "$VIRTIO_URL_LC" != */latest/* \
    && "$VIRTIO_URL_LC" != */stable/* \
    && "$VIRTIO_URL_LC" != */latest \
    && "$VIRTIO_URL_LC" != */stable ]] \
    || die "MIOS-PIN-MISSING: [build.artifacts.virtio_win].url must be a pinned release URL"
[[ "$VIRTIO_SHA256" =~ ^[0-9a-f]{64}$ ]] \
    || die "MIOS-PIN-MISSING: [build.artifacts.virtio_win] requires a valid 64-hex sha256 in mios.toml"

VIRTIO_DIR="${MIOS_SHARE_DIR}/virtio"
VIRTIO_DEST="${VIRTIO_DIR}/virtio-win.iso"
mkdir -p "$VIRTIO_DIR"
VIRTIO_TMP=""
_cleanup_virtio_tmp() {
    local rc=$?
    [[ -n "${VIRTIO_TMP:-}" ]] && rm -f -- "$VIRTIO_TMP"
    VIRTIO_TMP=""
    return "$rc"
}
trap _cleanup_virtio_tmp EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

VIRTIO_TMP="$(mktemp "${VIRTIO_DIR}/.virtio-win.iso.XXXXXX")"
if [[ -n "$VIRTIO_VENDORED" ]]; then
    [[ ! -L "$VIRTIO_VENDORED" ]] \
        || die "virtio-win.iso: configured [build.artifacts.virtio_win].vendored must not be a symlink: ${VIRTIO_VENDORED}"
    [[ -f "$VIRTIO_VENDORED" && -r "$VIRTIO_VENDORED" && -s "$VIRTIO_VENDORED" ]] \
        || die "virtio-win.iso: configured [build.artifacts.virtio_win].vendored is missing, empty, or unreadable: ${VIRTIO_VENDORED}"
    cp -f -- "$VIRTIO_VENDORED" "$VIRTIO_TMP"
    VIRTIO_GOT="$(sha256sum -- "$VIRTIO_TMP" | awk '{print $1}')" \
        || die "virtio-win.iso: failed to compute sha256 for vendored ${VIRTIO_VENDORED}"
    [[ "$VIRTIO_GOT" == "$VIRTIO_SHA256" ]] \
        || mios_ul_integrity_fail "virtio-win.iso: vendored ${VIRTIO_VENDORED} sha256 ${VIRTIO_GOT} != [build.artifacts.virtio_win] ${VIRTIO_SHA256}"
    VIRTIO_PROMOTE_MSG="VirtIO-Win ISO verified from vendored copy (${VIRTIO_GOT:0:16}...)"
else
    mios_fetch_verified "$VIRTIO_URL" "$VIRTIO_TMP" "$VIRTIO_SHA256" "virtio-win.iso"
    VIRTIO_PROMOTE_MSG="VirtIO-Win ISO fetched and verified (${VIRTIO_SHA256:0:16}...)"
fi
chmod 0644 -- "$VIRTIO_TMP"
mv -f -T -- "$VIRTIO_TMP" "$VIRTIO_DEST"
VIRTIO_TMP=""
trap - EXIT INT TERM
mios_ok "$VIRTIO_PROMOTE_MSG"

mios_ok "Virtualization stack ready"

mkdir -p /etc/mios
/usr/libexec/mios/mios-metal-vfio-gen > /etc/mios/metal-vfio.env
mios_ok "Materialized metal-vfio.env"

/usr/libexec/mios/mios-metal-mesh-gen > /etc/mios/metal-mesh.env
mios_ok "Materialized metal-mesh.env"
