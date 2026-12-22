#!/usr/bin/env bash
# AI-hint: bash Builds a verity-rooted Unified Kernel Image (UKI) when the mios.toml flag asks for it; use this t...
# AI-doc: usr/share/doc/mios/manual/lib.md
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/common.sh"
source "${SCRIPT_DIR}/packages.sh"

source "${SCRIPT_DIR}/mios-toml-scalar.sh"

_ws7_is_true() {
    case "${1:-}" in
        true|TRUE|True|1|yes|YES|on|ON) return 0 ;;
        *) return 1 ;;
    esac
}

ws7_build_verity_uki() {
    local enable
    enable="$(mios_toml_scalar uki verity_uki_build)"
    enable="${enable:-${MIOS_UKI_VERITY_UKI_BUILD:-false}}"
    if ! _ws7_is_true "$enable"; then
        log "[ws7] verity-rooted UKI build disabled"
        return 0
    fi

    if ! command -v ukify >/dev/null 2>&1; then
        warn "[ws7] ukify not found"
        return 0
    fi

    local cmdline_file="/usr/lib/kernel/cmdline"
    local cmdline=""
    [[ -f "$cmdline_file" ]] && cmdline="$(tr -d '\n' < "$cmdline_file")"

    local kver kdir vmlinuz initrd out_dir out
    kver="$(find /usr/lib/modules/ -mindepth 1 -maxdepth 1 -printf '%f\n' 2>/dev/null | sort -V | tail -1)"
    if [[ -z "$kver" ]]; then
        warn "[ws7] no kernel under /usr/lib/modules"
        return 0
    fi
    kdir="/usr/lib/modules/${kver}"
    vmlinuz="${kdir}/vmlinuz"
    initrd="${kdir}/initramfs.img"
    out_dir="/usr/lib/modules/${kver}"
    out="${out_dir}/mios-verity.efi"

    if [[ ! -f "$vmlinuz" ]]; then
        warn "[ws7] vmlinuz missing at $vmlinuz"
        return 0
    fi

    log "[ws7] building verity-rooted UKI for kernel ${kver}"
    log "[ws7]   cmdline: ${cmdline:-<empty>}"

    local ukify_args=(build
        --linux="$vmlinuz"
        --uname="$kver"
        --cmdline="$cmdline"
        --output="$out"
    )
    [[ -f "$initrd" ]] && ukify_args+=(--initrd="$initrd")

    if ukify "${ukify_args[@]}" 2>&1; then
        log "[ws7] UKI artifact written: $out"
        log "[ws7] NOTE: this is an unsigned/un-installed ARTIFACT. It is NOT the"
        log "[ws7] active boot entry. Signing + install + rollback"
        log "[ws7] test are the documented operator promotion steps. Booting an"
        log "[ws7] unsigned/required UKI BRICKS BOOT"
        log "[ws7] verity.require kargs until the promotion procedure passes"
    else
        warn "[ws7] ukify build failed"
    fi
}

main() {
    log "[ws7] UKI build step"
    ws7_build_verity_uki        || warn "[ws7] UKI build step degraded"
    log "[ws7] done"
    return 0
}

main "$@"
