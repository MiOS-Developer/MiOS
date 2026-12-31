#!/bin/bash
# AI-hint: Build-time check that the host GPU kernel modules ([build.host_gpu_drivers]: NVIDIA, amdgpu, xe, i915) are present for the image kernel and carry a module signature, MiOS-signed for the out-of-tree ones, so they load under lockdown on first boot.
# AI-related: usr/share/mios/mios.toml [build.host_gpu_drivers], automation/lib/module-sign.sh, automation/20-hardware.sh
# AI-functions: mios_verify_gpu_modules
#
# mios_verify_gpu_modules KVER
#   Reads the module lists from MIOS_TOML (default /usr/share/mios/mios.toml). For every listed module
#   that modinfo finds for KVER, requires a `signer` field; modules in `mios_signed` must name the
#   MiOS module-signing authority ([build.module_signing].authority). A module absent from the kernel
#   is reported, not failed (a vendor's driver need not exist in every image). Prints one line per
#   module. Returns 1 only when strict = true and a present module is unsigned or signed by another
#   authority; otherwise 0. MIOS_MODINFO overrides the modinfo command.

_gpuv_warn() { echo "WARN: $*" >&2; }
_gpuv_ok() { echo "OK: $*"; }

mios_verify_gpu_modules() {
    local kver="$1" toml="${MIOS_TOML:-/usr/share/mios/mios.toml}" modinfo="${MIOS_MODINFO:-modinfo}"
    local _w=_gpuv_warn _o=_gpuv_ok
    declare -F mios_warn >/dev/null && _w=mios_warn
    declare -F mios_ok >/dev/null && _o=mios_ok
    [[ -r "$toml" ]] || { "$_w" "GPU driver verify: $toml unreadable"; return 0; }
    local get=("${MIOS_TOML_GET:-/usr/bin/mios-toml-get}" --from "$toml") table=build.host_gpu_drivers
    "${get[@]}" --value build >/dev/null || { "$_w" "GPU driver verify: could not parse $toml"; return 0; }
    local strict auth mios_signed vendor mod signer present=0 bad=0
    strict="$("${get[@]}" --value "$table.strict" false)"
    auth="$("${get[@]}" --value build.module_signing.authority "")"
    mios_signed="$("${get[@]}" --lines "$table.mios_signed?")"
    while read -r vendor mod; do
        [[ -n "$mod" ]] || continue
        if ! "$modinfo" -k "$kver" -n "$mod" >/dev/null 2>&1; then
            "$_w" "GPU driver verify: $vendor/$mod not present for $kver"; continue
        fi
        present=$((present+1))
        signer="$("$modinfo" -k "$kver" -F signer "$mod" 2>/dev/null | head -1)"
        if [[ -z "$signer" ]]; then
            "$_w" "GPU driver verify: $vendor/$mod is UNSIGNED"; bad=$((bad+1))
        elif [[ $'\n'"$mios_signed"$'\n' == *$'\n'"$mod"$'\n'* && "$signer" != *"${auth%% *}"* ]]; then
            "$_w" "GPU driver verify: $vendor/$mod signed by '$signer', not the MiOS module authority"; bad=$((bad+1))
        else
            "$_o" "GPU driver verify: $vendor/$mod signed by '$signer'"
        fi
    done < <(for vendor in nvidia amd intel; do "${get[@]}" --lines "$table.$vendor?" | sed "s/^/$vendor /"; done)
    if (( bad )) && [[ "$strict" != @(|0|false) ]]; then return 1; fi
    "$_o" "GPU driver verify: $present module(s) present for $kver, $bad failing"
    return 0
}
