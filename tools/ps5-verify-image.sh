#!/usr/bin/env bash
# AI-hint: Read-only verifier for a built MiOS-PS5 image: boots assets (stage-1, kernel, initramfs) with sha256, GPU/controller/nfacct kernel evidence, session packages, ps5_control and units, and the root/rescue labels baked into stage-1, all against SSOT [ps5].
# AI-related: Containerfile.ps5, usr/libexec/mios/ps5/mios-ps5, usr/share/doc/mios/ps5.md, usr/share/mios/mios.toml, tests/test-ps5-verify-image.py
# AI-doc: usr/share/doc/mios/ps5.md
#
# usage: ps5-verify-image.sh [IMAGE] [--store root|user] [--revision SHA] [--config TOML]
#        ps5-verify-image.sh --rootfs DIR [--config TOML] [--revision SHA]
#
#   IMAGE       image reference; default [ps5].image from the config
#   --store     root (default: `sudo -n podman`, the root store) or user (`podman`)
#   --rootfs    an unpacked image root; no container store is touched
#   --revision  also require this revision (label or usr/share/mios/source-revision)
#   --config    mios.toml to read [ps5] from (default: the one beside this tool)
#
# Read-only: the image is only mounted (never run, built, pulled, tagged or
# removed); the few files checked are copied to a scratch directory, which is
# deleted on exit. One PASS/FAIL line per check; exit 1 on any FAIL.
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/.." && pwd)"
config="$repo/usr/share/mios/mios.toml"
store=root image="" rootfs="" want_rev=""

while [ $# -gt 0 ]; do
    case "$1" in
        --store) store="${2:?--store needs root|user}"; shift ;;
        --rootfs) rootfs="${2:?--rootfs needs a directory}"; shift ;;
        --revision) want_rev="${2:?--revision needs a sha}"; shift ;;
        --config) config="${2:?--config needs a file}"; shift ;;
        -h|--help) sed -n 5,16p "$0"; exit 0 ;;
        -*) echo "ps5-verify-image: unknown option $1" >&2; exit 2 ;;
        *) image="$1" ;;
    esac
    shift
done
case "$store" in root|user) ;; *) echo "ps5-verify-image: --store must be root or user" >&2; exit 2 ;; esac

ps5cfg() { # key default  (env MIOS_PS5_<KEY> wins, then the TOML [ps5] table)
    local env="MIOS_PS5_$(printf '%s' "$1" | tr '[:lower:]' '[:upper:]')"
    if [ -n "${!env:-}" ]; then printf '%s' "${!env}"; return; fi
    python3 -I - "$config" "$1" "$2" <<'PY'
import sys, tomllib
try:
    with open(sys.argv[1], "rb") as fh:
        v = tomllib.load(fh).get("ps5", {}).get(sys.argv[2])
except (OSError, tomllib.TOMLDecodeError):
    v = None
print(sys.argv[3] if v in (None, "") else v, end="")
PY
}

root_label="$(ps5cfg root_label mios-ps5-m2)"
rescue_label="$(ps5cfg rescue_label mios-ps5-rescue)"
[ -n "$image" ] || image="$(ps5cfg image localhost/mios-ps5:latest)"
read -r -a kargs_want < <(python3 -I - "$config" <<'PY'
import sys, tomllib
try:
    with open(sys.argv[1], "rb") as fh:
        print(" ".join(tomllib.load(fh).get("ps5", {}).get("kargs", [])))
except (OSError, tomllib.TOMLDecodeError):
    print("")
PY
)

scratch="$(mktemp -d "${MIOS_PS5_VERIFY_TMP:-${TMPDIR:-/var/tmp}}/ps5-verify.XXXXXX")" || exit 2
mounted=""
priv() { if [ "$store" = root ]; then sudo -n "$@"; else "$@"; fi; }
pod() { if [ "$store" = root ]; then sudo -n podman "$@"; else podman "$@"; fi; }
cleanup() {
    [ -z "$mounted" ] || pod image unmount "$mounted" >/dev/null 2>&1
    rm -rf "$scratch"
}
trap cleanup EXIT

fails=0
pass() { printf 'PASS %-22s %s\n' "$1" "$2"; }
fail() { printf 'FAIL %-22s %s\n' "$1" "$2"; fails=$((fails + 1)); }
check() { # name, then a command; message on stdout of the command
    local name="$1" out; shift
    if out="$("$@" 2>&1)"; then pass "$name" "$out"; else fail "$name" "$out"; fi
}

R=""            # the tree the file checks read
label=""        # image revision label (image mode only)
if [ -n "$rootfs" ]; then
    [ -d "$rootfs" ] || { echo "ps5-verify-image: no directory $rootfs" >&2; exit 2; }
    R="$(cd "$rootfs" && pwd)"
    pass image "rootfs $R"
else
    if ! pod image exists "$image" 2>/dev/null; then
        fail image "$image not in the $store store"
        echo "ps5-verify-image: 1 check failed" >&2
        exit 1
    fi
    id="$(pod image inspect "$image" --format '{{.Id}}' 2>/dev/null)"
    pass image "$image id=${id:0:12} store=$store"
    label="$(pod image inspect "$image" --format '{{index .Labels "org.opencontainers.image.revision"}}' 2>/dev/null)"
    [ "$label" = "<no value>" ] && label=""
    mp="$(pod image mount "$image" 2>/dev/null | tail -n 1)"
    if [ -z "$mp" ] || ! priv test -d "$mp"; then
        fail mount "could not mount $image read-only"
        echo "ps5-verify-image: 1 check failed" >&2
        exit 1
    fi
    mounted="$image"
    # Copy only the evidence, then check the copy.
    R="$scratch/root"; mkdir -p "$R"
    pull=(usr/lib/modules usr/lib/ps5-boot usr/libexec/mios/ps5 usr/lib/bootc/kargs.d
          usr/lib/systemd/system usr/lib/firmware/amdgpu usr/share/wayland-sessions
          usr/bin/gamescope usr/bin/steam usr/bin/Hyprland usr/bin/miosd usr/bin/kexec usr/sbin/kexec
          etc/hostname usr/share/mios/source-revision usr/share/mios/source-state
          usr/lib/environment.d etc/profile.d usr/lib/NetworkManager/conf.d usr/lib/modprobe.d)
    # Skip bulky module trees: only the metadata files are evidence.
    if [ "$store" = root ]; then
        sudo -n tar -C "$mp" --ignore-failed-read --exclude='*.ko' --exclude='*.ko.*' \
            --exclude='usr/lib/modules/*/kernel' --exclude='usr/lib/modules/*/extra' \
            --exclude='usr/lib/modules/*/updates' -cf - "${pull[@]}" 2>/dev/null | tar -C "$R" -xf - 2>/dev/null
    else
        tar -C "$mp" --ignore-failed-read --exclude='*.ko' --exclude='*.ko.*' \
            --exclude='usr/lib/modules/*/kernel' -cf - "${pull[@]}" 2>/dev/null | tar -C "$R" -xf - 2>/dev/null
    fi
fi

has() { [ -e "$R/$1" ] || [ -L "$R/$1" ]; }
nonempty() { [ -s "$R/$1" ]; }
sha() { sha256sum "$R/$1" | cut -d' ' -f1; }

# --- revision -------------------------------------------------------------
srcrev=""
nonempty usr/share/mios/source-revision && srcrev="$(tr -d '[:space:]' < "$R/usr/share/mios/source-revision")"
rev_check() {
    local have="${label:-$srcrev}"
    [ -n "$have" ] || { echo "no revision label and no usr/share/mios/source-revision"; return 1; }
    if [ -n "$label" ] && [ -n "$srcrev" ] && [ "$label" != "$srcrev" ]; then
        echo "label $label differs from source-revision $srcrev"; return 1
    fi
    if [ -n "$want_rev" ] && [ "${have:0:${#want_rev}}" != "$want_rev" ] && [ "${want_rev:0:${#have}}" != "$have" ]; then
        echo "revision $have, wanted $want_rev"; return 1
    fi
    echo "revision $have"
}
check revision rev_check

# --- boot assets ----------------------------------------------------------
asset() { # path -> prints "path sha256 size"
    local p="$1"
    has "$p" || { echo "missing $p"; return 1; }
    nonempty "$p" || { echo "$p is empty"; return 1; }
    echo "$p sha256=$(sha "$p") bytes=$(stat -L -c %s "$R/$p")"
}
check stage1 asset usr/lib/ps5-boot/stage1.img

kver=""
kernels=()
for k in "$R"/usr/lib/modules/*/vmlinuz; do [ -e "$k" ] && kernels+=("$k"); done
if [ "${#kernels[@]}" -eq 1 ]; then
    kver="$(basename "$(dirname "${kernels[0]}")")"
fi
kcheck() { # file-under-modules-dir
    [ -n "$kver" ] || { echo "expected exactly one kernel under usr/lib/modules, found ${#kernels[@]}"; return 1; }
    asset "usr/lib/modules/$kver/$1"
}
check kernel kcheck vmlinuz
check initramfs kcheck initramfs.img

# --- kernel evidence: GPU + controller ------------------------------------
kcfg="usr/lib/modules/$kver/config"
cfg_ym() { # CONFIG_X ... : each must be y or m
    nonempty "$kcfg" || { echo "no kernel config at $kcfg"; return 1; }
    local c v out="" bad=""
    for c in "$@"; do
        v="$(sed -n "s/^$c=\\(.*\\)$/\\1/p" "$R/$kcfg")"
        case "$v" in y|m) out+=" $c=$v" ;; *) bad+=" $c(${v:-unset})" ;; esac
    done
    [ -z "$bad" ] || { echo "not enabled:$bad"; return 1; }
    echo "${out# }"
}
check kernel-nvme cfg_ym CONFIG_BLK_DEV_NVME
nvme_builtin() {
    grep -qx 'CONFIG_BLK_DEV_NVME=y' "$R/$kcfg" 2>/dev/null &&
        echo "CONFIG_BLK_DEV_NVME=y (stage-1 sees the M.2 SSD)" ||
        { echo "NVMe is not built in"; return 1; }
}
check kernel-nvme-builtin nvme_builtin
check kernel-gpu cfg_ym CONFIG_DRM_AMDGPU
fw() {
    local n=0 f
    for f in "$R"/usr/lib/firmware/amdgpu/cyan_skillfish2_*; do
        [ -e "$f" ] || [ -L "$f" ] || continue
        case "$f" in *.xz|*.zst) echo "compressed blob $(basename "$f") (PS5 amdgpu patches oops on it)"; return 1 ;; esac
        n=$((n + 1))
    done
    [ "$n" -gt 0 ] || { echo "no usr/lib/firmware/amdgpu/cyan_skillfish2_* blobs"; return 1; }
    echo "$n uncompressed cyan_skillfish2 blobs"
}
check gpu-firmware fw
check kernel-controller cfg_ym CONFIG_HID_PLAYSTATION CONFIG_BT_HCIBTUSB
check kernel-nfacct cfg_ym CONFIG_NETFILTER_XT_MATCH_NFACCT CONFIG_NETFILTER_NETLINK_ACCT

# --- graphical session ----------------------------------------------------
session() {
    local miss="" p
    for p in usr/bin/gamescope usr/bin/steam usr/share/wayland-sessions/mios-ps5-gaming.desktop; do
        has "$p" || miss+=" $p"
    done
    grep -qs 'mios-ps5 gaming-session' "$R/usr/share/wayland-sessions/mios-ps5-gaming.desktop" ||
        miss+=" gaming-session-Exec"
    [ -z "$miss" ] || { echo "missing:$miss"; return 1; }
    echo "gamescope, steam, MiOS-PS5 Gaming session"
}
check session-packages session
desktop() {
    has usr/bin/Hyprland || has usr/share/wayland-sessions/hyprland.desktop ||
        { echo "no desktop session (Hyprland) besides the gaming session"; return 1; }
    echo "desktop session present"
}
check desktop-session desktop

# --- ps5_control and units ------------------------------------------------
ctl() {
    [ -x "$R/usr/libexec/mios/ps5/ps5_control" ] && [ -s "$R/usr/libexec/mios/ps5/ps5_control" ] ||
        { echo "usr/libexec/mios/ps5/ps5_control missing, empty or not executable"; return 1; }
    [ -x "$R/usr/libexec/mios/ps5/mios-ps5" ] || { echo "mios-ps5 tool not executable"; return 1; }
    echo "ps5_control sha256=$(sha usr/libexec/mios/ps5/ps5_control)"
}
check ps5-control ctl
units() {
    local u miss=""
    for u in mios-ps5-control.service mios-ps5-clock-sync.service mios-ps5-warm-reboot.service boot-efi.mount; do
        nonempty "usr/lib/systemd/system/$u" || miss+=" $u"
    done
    grep -qs 'ps5_control' "$R/usr/lib/systemd/system/mios-ps5-control.service" || miss+=" (control unit does not run ps5_control)"
    [ -z "$miss" ] || { echo "missing:$miss"; return 1; }
    echo "control, clock-sync, warm-reboot, boot-efi"
}
check ps5-units units

# --- labels baked into the boot configuration -----------------------------
stage1_init() {
    local img="$R/usr/lib/ps5-boot/stage1.img"
    [ -s "$img" ] || return 1
    { zstd -dc "$img" 2>/dev/null || cat "$img"; } | cpio -i --to-stdout --quiet init 2>/dev/null
}
labels() {
    local init got_root got_resc
    init="$(stage1_init)"
    [ -n "$init" ] || { echo "cannot read init out of stage1.img"; return 1; }
    got_root="$(sed -n 's/^ROOT=//p' <<<"$init" | head -n1)"
    got_resc="$(sed -n 's/^FALLBACK=//p' <<<"$init" | head -n1)"
    local bad=""
    [ "$got_root" = "LABEL=$root_label" ] || bad+=" root=${got_root:-none}(want LABEL=$root_label)"
    [ "$got_resc" = "LABEL=$rescue_label" ] || bad+=" rescue=${got_resc:-none}(want LABEL=$rescue_label)"
    [ -z "$bad" ] || { echo "stage-1 labels wrong:$bad"; return 1; }
    echo "stage-1 ROOT=$got_root FALLBACK=$got_resc"
}
check boot-labels labels
kargs_check() {
    local f="$R/usr/lib/bootc/kargs.d/10-mios-ps5.toml" k miss=""
    [ -s "$f" ] || { echo "missing usr/lib/bootc/kargs.d/10-mios-ps5.toml"; return 1; }
    for k in "${kargs_want[@]}"; do grep -qF "\"$k\"" "$f" || miss+=" $k"; done
    [ -z "$miss" ] || { echo "kargs missing:$miss"; return 1; }
    echo "${#kargs_want[@]} [ps5].kargs present"
}
check boot-kargs kargs_check

if [ "$fails" -gt 0 ]; then
    echo "ps5-verify-image: $fails check(s) failed" >&2
    exit 1
fi
echo "ps5-verify-image: all checks passed"
