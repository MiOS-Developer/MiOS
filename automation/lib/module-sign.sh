#!/bin/bash
# AI-hint: Signs out-of-tree kernel modules (akmods: Xbox, NVIDIA fallback, kvmfr) at image build with the MiOS fleet module-signing key from the mios_module_signing_key build secret, so they load under the image's lockdown and module.sig_enforce kargs once the MiOS CA is MOK-enrolled.
# AI-related: usr/share/mios/mios.toml [build.module_signing], automation/20-hardware.sh, automation/68-bake-kvmfr.sh, usr/share/mios/pki/
# AI-functions: mios_sign_modules
#
# mios_sign_modules KVER DIR...
#   Signs every *.ko, *.ko.xz and *.ko.zst under each DIR with sign-file from kernel-devel-KVER.
#   A module already carrying a signature (akmods signs with its throwaway build key) has that
#   signature stripped first, so each module ends with exactly one MiOS signature.
#   No secret: warns and leaves the modules as they are (they then load only where Secure Boot
#   and lockdown are off). Never fatal; the private key is read from the tmpfs secret only.

mios_sign_modules() {
    local kver="$1"; shift
    local key="/run/secrets/${MIOS_BUILD_MODULE_SIGNING_SECRET_NAME:-mios_module_signing_key}"
    local cert="${MIOS_BUILD_MODULE_SIGNING_SIGNING_CERT:-/usr/share/mios/pki/mios-module-signing.der}"
    local sign_file="/usr/src/kernels/$kver/scripts/sign-file"
    local _say_warn=warn _say_ok=log
    declare -F mios_warn >/dev/null && _say_warn=mios_warn
    declare -F mios_ok >/dev/null && _say_ok=mios_ok
    if [[ ! -s "$key" ]]; then
        "$_say_warn" "Module signing: no $key build secret; out-of-tree modules for $kver stay unsigned"
        return 0
    fi
    if [[ ! -s "$cert" ]]; then "$_say_warn" "Module signing: $cert missing; modules unsigned"; return 0; fi
    if [[ ! -x "$sign_file" ]]; then "$_say_warn" "Module signing: $sign_file missing (kernel-devel-$kver); modules unsigned"; return 0; fi
    local dir ko raw n=0 bad=0
    for dir in "$@"; do
        [[ -d "$dir" ]] || continue
        while IFS= read -r -d '' ko; do
            case "$ko" in
                *.ko.xz)  raw="${ko%.xz}";  xz -dc -- "$ko" > "$raw" || { bad=$((bad+1)); continue; } ;;
                *.ko.zst) raw="${ko%.zst}"; zstd -qdc -- "$ko" > "$raw" || { bad=$((bad+1)); continue; } ;;
                *)        raw="$ko" ;;
            esac
            python3 - "$raw" <<'PY' || { bad=$((bad+1)); continue; }
import struct, sys
p = sys.argv[1]
magic = b"~Module signature appended~\n"
d = open(p, "rb").read()
if d.endswith(magic):
    # struct module_signature: algo, hash, id_type, signer_len, key_id_len, pad[3], sig_len (be32)
    info = d[-len(magic) - 12:-len(magic)]
    _, _, _, signer_len, key_id_len, _, _, _, sig_len = struct.unpack(">BBBBBBBBI", info)
    d = d[:len(d) - len(magic) - 12 - sig_len - signer_len - key_id_len]
    open(p, "wb").write(d)
PY
            if "$sign_file" sha256 "$key" "$cert" "$raw"; then
                case "$ko" in
                    *.ko.xz)  xz -f --check=crc32 --lzma2=dict=1MiB -- "$raw" ;;
                    *.ko.zst) zstd -qf --rm -- "$raw" ;;
                esac
                n=$((n+1))
            else
                bad=$((bad+1))
                [[ "$raw" != "$ko" ]] && rm -f -- "$raw"
            fi
        done < <(find "$dir" -type f \( -name '*.ko' -o -name '*.ko.xz' -o -name '*.ko.zst' \) -print0)
    done
    if (( bad )); then "$_say_warn" "Module signing: signed $n, FAILED $bad module(s) for $kver"
    else "$_say_ok" "Module signing: signed $n out-of-tree module(s) for $kver with the MiOS fleet key"; fi
    return 0
}
