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
    local plan
    plan="$(python3 -I - "$toml" <<'PY'
import sys, tomllib
t = tomllib.load(open(sys.argv[1], "rb"))["build"]
g = t.get("host_gpu_drivers", {})
auth = t.get("module_signing", {}).get("authority", "")
signed = set(g.get("mios_signed", []))
print("strict", "1" if g.get("strict") else "0")
print("authority", auth)
for vendor in ("nvidia", "amd", "intel"):
    for m in g.get(vendor, []):
        print("mod", vendor, m, "1" if m in signed else "0")
PY
)" || { "$_w" "GPU driver verify: could not parse $toml"; return 0; }
    local strict=0 auth="" kind a b c signer present=0 bad=0
    while read -r kind a b c; do
        case "$kind" in
            strict) strict="$a" ;;
            authority) auth="$a $b $c" ; auth="${auth%"${auth##*[![:space:]]}"}" ;;
        esac
    done <<<"$plan"
    local vendor mod need
    while read -r kind vendor mod need; do
        [[ "$kind" == mod ]] || continue
        if ! "$modinfo" -k "$kver" -n "$mod" >/dev/null 2>&1; then
            "$_w" "GPU driver verify: $vendor/$mod not present for $kver"; continue
        fi
        present=$((present+1))
        signer="$("$modinfo" -k "$kver" -F signer "$mod" 2>/dev/null | head -1)"
        if [[ -z "$signer" ]]; then
            "$_w" "GPU driver verify: $vendor/$mod is UNSIGNED"; bad=$((bad+1))
        elif [[ "$need" == 1 && "$signer" != *"${auth%% *}"* ]]; then
            "$_w" "GPU driver verify: $vendor/$mod signed by '$signer', not the MiOS module authority"; bad=$((bad+1))
        else
            "$_o" "GPU driver verify: $vendor/$mod signed by '$signer'"
        fi
    done <<<"$plan"
    if (( bad )) && [[ "$strict" == 1 ]]; then return 1; fi
    "$_o" "GPU driver verify: $present module(s) present for $kver, $bad failing"
    return 0
}
