#!/usr/bin/env bash
# MIOS_APPLY_CLASS=bake-only
# AI-hint: Builds, signs, and embeds the Looking Glass kvmfr kernel module into the image during the container build process to enable high-performance KVMFR support for the guest.
set -euo pipefail

for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

source "$(dirname "$0")/lib/common.sh"

KVER="$(find /usr/lib/modules/ -mindepth 1 -maxdepth 1 -printf "%f\n" 2>/dev/null | sort -V | tail -1)"
if [[ -z "$KVER" ]]; then
    mios_warn "No kernel modules directory; cannot determine kernel version"
    mios_skip "kvmfr bake - Looking Glass runs IVSHMEM-only mode"
    exit 0
fi
mios_log "Building against kernel: $KVER"

if [[ ! -d "/usr/src/kernels/$KVER" ]]; then
    mios_log "Installing kernel-devel-$KVER"
    set +e
    $DNF_BIN "${DNF_SETOPT[@]}" install -y "${DNF_OPTS[@]}" "kernel-devel-$KVER" >/dev/null 2>&1
    RC=$?
    set -e
    if [[ $RC -ne 0 ]]; then
        set +e
        AVAIL="$(rpm -qa 'kernel-devel*' 2>/dev/null | tr '\n' ' ')"
        set -e
        mios_skip "no exact kernel-devel for $KVER (dnf rc=$RC; installed: ${AVAIL:-none})"
        mios_warn "The ucore-hci base kernel $KVER is typically newer/older than"
        mios_warn "F44's repo-published kernel-devel. Project principle is 'never"
        mios_warn "Upgrade base kernel in-container', so kvmfr is skipped here"
        mios_warn "Looking Glass still works in IVSHMEM-only mode. To enable kvmfr"
        mios_warn "On the booted image once the kernel matches, run:"
        mios_warn "  sudo dnf install kernel-devel-\$ akmod-kvmfr"
        mios_warn "  sudo akmods"
        exit 0
    fi
fi

mios_log "Enabling hikariknight/looking-glass-kvmfr COPR"
set +e
$DNF_BIN "${DNF_SETOPT[@]}" copr enable -y hikariknight/looking-glass-kvmfr 2>/dev/null
set -e

mios_log "Installing akmod-kvmfr"
set +e
$DNF_BIN "${DNF_SETOPT[@]}" install -y "${DNF_OPTS[@]}" akmod-kvmfr >/dev/null 2>&1
RC=$?
set -e
if [[ $RC -ne 0 ]]; then
    mios_skip "akmod-kvmfr install failed (rc=$RC; COPR unreachable or package missing)"
    mios_warn "Verify COPR enabled: dnf5 copr list | grep looking-glass-kvmfr"
    exit 0
fi

mios_log "Akmods"
set +e
akmods --force --kernels "$KVER" 2>&1 | sed 's/^/[akmods] /'
RC=${PIPESTATUS[0]}
set -e
if [[ $RC -ne 0 ]]; then
    mios_skip "akmods build failed (rc=$RC)"
    mios_warn "Checking /var/cache/akmods/kvmfr/ for build log"
    find /var/cache/akmods/ -name '*.log' -exec tail -50 {} \; 2>/dev/null || true
    exit 0
fi

KMOD_PATH="/usr/lib/modules/$KVER/extra/kvmfr/kvmfr.ko"
if [[ -f "$KMOD_PATH" ]] || [[ -f "${KMOD_PATH}.xz" ]] || [[ -f "${KMOD_PATH}.zst" ]]; then
    mios_ok "Kvmfr.ko baked at /usr/lib/modules/$KVER/extra/kvmfr/"
    ls -la "/usr/lib/modules/$KVER/extra/kvmfr/"
else
    mios_skip "kvmfr.ko not found after akmods build"
    mios_warn "Listing /usr/lib/modules/$KVER/extra/:"
    ls -la "/usr/lib/modules/$KVER/extra/" 2>/dev/null || mios_warn "No extra/ dir"
    exit 0
fi

mios_log "Depmod -a -b /usr $KVER"
depmod -a -b /usr "$KVER" || mios_warn "Depmod failed"

# Signed with the MiOS fleet module key ([build.module_signing]) like every other out-of-tree module.
# shellcheck source=automation/lib/module-sign.sh
source "$(dirname "$0")/lib/module-sign.sh"
mios_sign_modules "$KVER" "/usr/lib/modules/$KVER/extra/kvmfr"

# mios_verify_module_signatures ROOT ENFORCE: every extra/*.ko[.xz|.zst] under ROOT must carry a module
# signature (modinfo -F sig_id, else the appended-signature magic). ENFORCE=true fails the bake.
mios_verify_module_signatures() {
    local root="$1" enforce="$2" ko tmp n=0 bad=0 sid
    while IFS= read -r -d '' ko; do
        n=$((n+1)); sid=""
        case "$ko" in
            *.ko.xz)  tmp="$(mktemp)"; xz -dc -- "$ko" > "$tmp" 2>/dev/null || true ;;
            *.ko.zst) tmp="$(mktemp)"; zstd -qdc -- "$ko" > "$tmp" 2>/dev/null || true ;;
            *)        tmp="" ;;
        esac
        local f="${tmp:-$ko}"
        sid="$(modinfo -F sig_id "$f" 2>/dev/null || true)"
        if [[ -z "$sid" ]] && tail -c 28 "$f" 2>/dev/null | grep -aq '~Module signature appended~'; then sid=pkcs7; fi
        [[ -n "$tmp" ]] && rm -f "$tmp"
        if [[ -z "$sid" ]]; then bad=$((bad+1)); mios_warn "UNSIGNED out-of-tree module: $ko"; fi
    done < <(find "$root" -type f \( -name '*.ko' -o -name '*.ko.xz' -o -name '*.ko.zst' \) -print0 2>/dev/null)
    if (( bad )) && [[ "$enforce" == true ]]; then
        mios_warn "enforce_module_signing: $bad of $n out-of-tree module(s) unsigned; failing the bake"
        return 1
    fi
    mios_log "Module signature check: $((n-bad))/$n signed (enforce=$enforce)"
    return 0
}
_ENFORCE="${MIOS_SECURITY_SECUREBOOT_ENFORCE_MODULE_SIGNING:-$(sed -n '/^\[security\.secureboot\]/,/^\[/{s/^enforce_module_signing[[:space:]]*=[[:space:]]*\(true\|false\).*/\1/p}' "$(dirname "$0")/../usr/share/mios/mios.toml" /usr/share/mios/mios.toml 2>/dev/null | head -1)}"
if [[ "${MIOS_VERIFY_FUNCTIONS_ONLY:-}" != 1 ]]; then
    mios_verify_module_signatures "/usr/lib/modules/$KVER/extra" "${_ENFORCE:-false}" || exit 1
fi

# fetch-verify (task_1645): this bake fetches no git source; the COPR build input is recorded by NEVRA.
_FV_SBOM="${MIOS_BUILD_FETCH_VERIFY_SBOM:-/usr/share/mios/artifacts/sbom/fetch-refs.tsv}"
if command -v miosd >/dev/null 2>&1 && miosd fetch-verify --help >/dev/null 2>&1; then
    miosd fetch-verify record --name kvmfr --kind rpm --source hikariknight/looking-glass-kvmfr --ref "$(rpm -q akmod-kvmfr 2>/dev/null || echo unknown)" --digest "$(rpm -q --qf '%{SIGMD5}' akmod-kvmfr 2>/dev/null || echo unknown)" --sbom "$_FV_SBOM"
else
mkdir -p "$(dirname "$_FV_SBOM")" && printf '%s\t%s\t%s\t%s\t%s\n' kvmfr rpm hikariknight/looking-glass-kvmfr \
    "$(rpm -q akmod-kvmfr 2>/dev/null || echo unknown)" "$(rpm -q --qf '%{SIGMD5}' akmod-kvmfr 2>/dev/null || echo unknown)" >> "$_FV_SBOM"
fi

mios_ok "Kvmfr.ko installed under /usr/lib/modules/$KVER/extra/kvmfr/"
