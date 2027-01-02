#!/usr/bin/env bash
# AI-hint: Builds MiOS-Field images as an ordinary user: `memtest` (small UEFI memory test), `build` (the whole Ventoy drive) and `mios` (replace only MiOS on a drive or image). Settings: mios.toml [field.*].
# AI-related: usr/share/mios/mios.toml, installation/mios-common.sh, src/mios-rs/mios-tests/src/windows_and_installer/disks_and_media.rs, usr/share/mios/ventoy/ventoy.json
set -euo pipefail

SELF="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="${MIOS_ROOT:-$(cd "$SELF/.." && pwd)}"
_MIOS_REPO_ROOT="$ROOT/usr/share/mios"
. "$SELF/mios-common.sh"
export PATH="$PATH:/usr/sbin" MTOOLS_SKIP_CHECK=1
CACHE="${MIOS_FIELD_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/mios/field}"
START=2048            # first partition, in 512-byte sectors
VENTOY_SECTORS=65536  # Ventoy's own partition has this fixed size
DATA_GUID=EBD0A0A2-B9E5-4433-87C0-68B6B72699C7
MEMTEST_PATH="Live_Operating_Systems/Memtest86+.efi"
TARGET_COPY=/root/mios-field-drive   # where install-mios.sh copies MiOS on the new machine
DRY_RUN=0

usage() {
    cat <<USAGE
Usage: ${0##*/} [--dry-run] COMMAND ...

  memtest IMAGE [FILE...]    Small image that starts Memtest86+ on a UEFI machine (Secure
                             Boot off). FILE... is copied next to it, for example
                             instructions. Memtest86+ saves its reports there too.
  build [--dry-run] IMAGE [DIR...]
                             The field drive: Ventoy, the start entries in mios.toml
                             [field.image.files.*], the memory test and MiOS. The content
                             of each DIR is copied to the drive.
  verify DIR                 Check a mounted data partition holds every required path.
  publish IMAGE@DIGEST ARCHIVE OUTPUT MIOS BOOTSTRAP
                             Sign and verify a new Field release directory from two
                             reviewed local checkouts and the matching OCI archive.
                             Uses the configured Cosign publisher and transparency log.
  mios TARGET [MIOS [BOOTSTRAP]]
                             Replace only MiOS. TARGET is an image, or the mounted
                             $(mios_ssot_value field.repo_partition label) volume of a drive. MIOS and BOOTSTRAP are a Git
                             checkout or address; the default is this checkout and the
                             published bootstrap repository.

Nothing here needs root. Write an image to a drive with dd. Downloads: $CACHE
USAGE
}

need() { local c; for c in "$@"; do command -v "$c" >/dev/null 2>&1 || die "missing program: $c"; done; }

setting() { # SECTION KEY
    local v; v="$(mios_ssot_value "$1" "$2")"
    [[ -n "$v" ]] || die "mios.toml has no [$1].$2"
    printf '%s\n' "$v"
}

fetch() { # URL SHA256 FILE -- download once; a file with a wrong checksum is never kept
    local url="$1" sum="$2" file="$3"
    if [[ ! -f "$file" ]]; then
        mkdir -p "$(dirname "$file")"
        log_info "downloading $url"
        curl -fsSL --retry 3 -A curl -o "$file.part" "$url" || die "download failed: $url (expected SHA-256 $sum)"
        sha256sum --status -c - <<<"$sum  $file.part" || { rm -f "$file.part"; die "wrong checksum: $url (expected SHA-256 $sum)"; }
        mv "$file.part" "$file"
    fi
    sha256sum --status -c - <<<"$sum  $file" || die "wrong checksum: $file for $url (expected SHA-256 $sum; delete it and try again)"
}

memtest_efi() { # -> path of the verified Memtest86+ EFI program
    need curl unzip openssl sbverify
    local version url dir efi
    version="$(setting field.memtest version)"; url="$(setting field.memtest url)"
    dir="$CACHE/memtest-$version"; efi="$dir/memtest.efi"
    fetch "$url/v$version/mt86plus_$version.binaries.zip" "$(setting field.memtest sha256)" "$dir/binaries.zip" >&2
    fetch "$(setting field.memtest ca_url)" "$(setting field.memtest ca_sha256)" "$dir/ca.cer" >&2
    unzip -p "$dir/binaries.zip" "mt86p_${version//./}_x86_64" > "$efi"
    openssl x509 -inform der -in "$dir/ca.cer" -out "$dir/ca.pem"
    sbverify --cert "$dir/ca.pem" "$efi" >/dev/null 2>&1 || { rm -f "$efi"; die "Memtest86+ $version: signature is not valid"; }
    printf '%s\n' "$efi"
}

cmd_memtest() { # IMAGE [FILE...]
    (( $# >= 1 )) || { usage >&2; exit 2; }
    need sfdisk mformat mmd mcopy
    local img="$1" efi mb part f
    shift
    efi="$(memtest_efi)" || exit 1
    mb="$(setting field.memtest size_mb)"
    rm -f "$img"
    truncate -s "${mb}M" "$img"
    # An MBR table with one FAT32 partition: UEFI starts from it, and Memtest86+ saves its
    # reports there. It never writes to an EFI system partition.
    printf 'label: dos\nstart=%s, type=c, bootable\n' "$START" | sfdisk -q "$img"
    part="$img@@$(( START * 512 ))"
    mformat -i "$part" -F -v "$(setting field.memtest label)" -T "$(( mb * 2048 - START ))" -H "$START" -h 64 -s 32 ::
    mmd -i "$part" ::/EFI ::/EFI/BOOT
    mcopy -i "$part" "$efi" ::/EFI/BOOT/BOOTX64.EFI
    for f in "$@"; do mcopy -i "$part" "$f" ::/; done
    log_ok "$img: Memtest86+ $(setting field.memtest version), starts with UEFI while Secure Boot is off"
}

# The start entries of the drive: one name per [field.image.files.NAME] table.
entries() { sed -n 's/^\[field\.image\.files\.\([a-z0-9_]*\)\].*/\1/p' "$_MIOS_REPO_ROOT/mios.toml"; }

menu_json() { # DIR -- Ventoy's settings for the files that are in DIR
    local d="$1" n p seen="" titles=() auto_pairs=() repl_uefi=() repl_legacy=()
    for n in $(entries); do
        p="/$(setting "field.image.files.$n" path)"
        titles+=("$p" "$(setting "field.image.files.$n" title)")
        seen+="|$p|"
    done
    if [[ -s "$d/Live_Operating_Systems/MiOS.iso" && "$seen" != *"|/Live_Operating_Systems/MiOS.iso|"* ]]; then
        titles+=("/Live_Operating_Systems/MiOS.iso" "Install MiOS (Immutable bootc Workstation & Agentic AI OS)")
        seen+="|/Live_Operating_Systems/MiOS.iso|"
    fi
    if [[ -s "$d/Live_Operating_Systems/MiOS-Xbox.iso" && "$seen" != *"|/Live_Operating_Systems/MiOS-Xbox.iso|"* ]]; then
        titles+=("/Live_Operating_Systems/MiOS-Xbox.iso" "Deploy MiOS-Xbox (Windows Gaming Edition - CompactOS)")
        seen+="|/Live_Operating_Systems/MiOS-Xbox.iso|"
    fi
    if [[ -s "$d/Live_Operating_Systems/Mini_Windows/MiOS_PE.wim" && "$seen" != *"|/Live_Operating_Systems/Mini_Windows/MiOS_PE.wim|"* ]]; then
        titles+=("/Live_Operating_Systems/Mini_Windows/MiOS_PE.wim" "MiOS-PE Mini Windows (Live Rescue & DISM Imaging Suite)")
        seen+="|/Live_Operating_Systems/Mini_Windows/MiOS_PE.wim|"
    fi
    titles+=("/$MEMTEST_PATH" "Memory test (Memtest86+, Secure Boot off)")
    if [[ -s "$d/Live_Operating_Systems/MiOS.iso" && -s "$d/ventoy/mios-oci-install.ks" ]]; then
        auto_pairs+=("/Live_Operating_Systems/MiOS.iso" "/ventoy/mios-oci-install.ks")
    fi
    if [[ -s "$d/Live_Operating_Systems/Fedora-Server.iso" && -s "$d/ventoy/mios-kickstart.cfg" ]]; then
        auto_pairs+=("/Live_Operating_Systems/Fedora-Server.iso" "/ventoy/mios-kickstart.cfg")
    fi
    if [[ -s "$d/Live_Operating_Systems/SystemRescue/SystemRescue.iso" && -s "$d/ventoy/sysrescue_grub.cfg" ]]; then
        repl_uefi+=("/Live_Operating_Systems/SystemRescue/SystemRescue.iso" "/boot/grub/grubsrcd.cfg" "/ventoy/sysrescue_grub.cfg")
    fi
    if [[ -s "$d/Live_Operating_Systems/SystemRescue/SystemRescue.iso" && -s "$d/ventoy/sysrescue_syslinux.cfg" ]]; then
        repl_legacy+=("/Live_Operating_Systems/SystemRescue/SystemRescue.iso" "/sysresccd/boot/syslinux/sysresccd_sys.cfg" "/ventoy/sysrescue_syslinux.cfg")
    fi
    local theme_file="" ventoy_color=""
    if [[ -s "$d/ventoy/theme/uefi/theme.txt" ]]; then
        theme_file="/ventoy/theme/uefi/theme.txt"
        ventoy_color="$(mios_ssot_value colors warning)"
    fi
    # shellcheck disable=SC2016  # jq variables
    jq -n \
        --arg theme "$theme_file" \
        --arg vcolor "$ventoy_color" \
        --argjson auto "$(jq -n '$ARGS.positional as $a | [range(0; $a | length; 2) | {image: $a[.], template: $a[. + 1]}]' --args "${auto_pairs[@]}")" \
        --argjson ruefi "$(jq -n '$ARGS.positional as $a | [range(0; $a | length; 3) | {iso: $a[.], org: $a[. + 1], new: $a[. + 2]}]' --args "${repl_uefi[@]}")" \
        --argjson rleg "$(jq -n '$ARGS.positional as $a | [range(0; $a | length; 3) | {iso: $a[.], org: $a[. + 1], new: $a[. + 2]}]' --args "${repl_legacy[@]}")" \
        '{control: [{VTOY_DEFAULT_MENU_MODE: "0"},
                    {VTOY_TREE_VIEW_MENU_STYLE: "1"},
                    {VTOY_DEFAULT_SEARCH_ROOT: "/Live_Operating_Systems"},
                    {VTOY_WIN11_BYPASS_CHECK: "1"},
                    {VTOY_LINUX_REMOUNT: "1"},
                    {VTOY_SECONDARY_BOOT_MENU: "1"}],
          menu_alias: [$ARGS.positional as $a | range(0; $a | length; 2) | {image: $a[.], alias: $a[. + 1]}]}
         + (if $theme == "" then {} else {theme: ({file: $theme} + (if $vcolor == "" then {} else {ventoy_color: $vcolor} end))} end)
         + (if ($auto | length) == 0 then {} else {auto_install: $auto} end)
         + (if ($ruefi | length) == 0 then {} else {conf_replace_uefi: $ruefi} end)
         + (if ($rleg | length) == 0 then {} else {conf_replace_legacy: $rleg} end)' \
        --args "${titles[@]}"
}

cmd_verify() { # DIR -- the mounted data partition: every required path is there, and ventoy.json names only files that exist
    [[ -d "${1:-}" ]] || { usage >&2; exit 2; }
    need jq
    local d="$1" n p missing=() want=() req_paths=()
    read -r -a req_paths <<< "$(setting field.image.verify required_paths)"
    want+=("${req_paths[@]}" "$MEMTEST_PATH")
    for n in $(entries); do want+=("$(setting "field.image.files.$n" path)"); done
    for p in "${want[@]}"; do [[ -s "$d/$p" ]] || missing+=("$p"); done
    if [[ -s "$d/ventoy/ventoy.json" ]]; then
        jq -e . "$d/ventoy/ventoy.json" >/dev/null 2>&1 || missing+=("ventoy/ventoy.json (not valid JSON)")
        while IFS= read -r p; do [[ -s "$d$p" ]] || missing+=("${p#/} (named in ventoy.json)"); done \
            < <(jq -r '(.menu_alias[]?.image), (.theme.file // empty), (.conf_replace_uefi[]?.new), (.conf_replace_legacy[]?.new), (.auto_install[]?.template)' "$d/ventoy/ventoy.json" 2>/dev/null)
        for n in $(entries); do
            jq -e --arg i "/$(setting "field.image.files.$n" path)" 'any(.menu_alias[]?; .image == $i)' "$d/ventoy/ventoy.json" >/dev/null 2>&1 \
                || missing+=("ventoy.json has no menu entry for $n")
        done
    fi
    (( ${#missing[@]} == 0 )) || die "the media layout is incomplete: ${missing[*]}"
    log_ok "$d: ${#want[@]} required paths present, ventoy.json consistent"
}

# Runs in a private user and mount namespace, where an ordinary user may mount the NTFS file.
cmd_fill() { # PARTITION_FILE MEMTEST_EFI [DIR...]
    local part="$1" efi="$2" mnt n d repo_label data_label
    shift 2
    mnt="$(mktemp -d)"
    ntfs-3g -o big_writes "$part" "$mnt"
    # shellcheck disable=SC2064  # mnt is known now
    trap "umount '$mnt'; rmdir '$mnt'" EXIT
    for d in "$@"; do cp -rT --preserve=timestamps "$d" "$mnt"; done
    for n in $(entries); do
        d="$mnt/$(setting "field.image.files.$n" path)"
        mkdir -p "$(dirname "$d")"
        cp "$CACHE/files/$n" "$d"
        cmp "$CACHE/files/$n" "$d" || die "$n was not written correctly"
    done
    mkdir -p "$mnt/$(dirname "$MEMTEST_PATH")" "$mnt/ventoy" "$mnt/autorun"
    cp "$efi" "$mnt/$MEMTEST_PATH"
    bash "$SELF/field-glass.sh" "$ROOT/usr/share/mios/ventoy/autorun" "$mnt"
    if [[ -f "$ROOT/usr/share/mios/ventoy/autorun/01-sysrescue-firstboot.sh" && ! -s "$mnt/autorun/01-sysrescue-firstboot.sh" ]]; then
        install -Dm0755 "$ROOT/usr/share/mios/ventoy/autorun/01-sysrescue-firstboot.sh" "$mnt/autorun/01-sysrescue-firstboot.sh"
    fi
    if [[ -f "$ROOT/field/loopback.cfg" && ! -s "$mnt/ventoy/ventoy_grub.cfg" ]]; then
        repo_label="$(setting field.repo_partition label)"
        data_label="$(setting field.data_partition label)"
        sed -e "s/@@REPO_LABEL@@/${repo_label}/g" -e "s/@@DATA_LABEL@@/${data_label}/g" \
            "$ROOT/field/loopback.cfg" > "$mnt/ventoy/ventoy_grub.cfg"
    fi
    if [[ -f "$ROOT/usr/share/mios/ventoy/mios-oci-install.ks" && ! -s "$mnt/ventoy/mios-oci-install.ks" ]]; then
        install -Dm0644 "$ROOT/usr/share/mios/ventoy/mios-oci-install.ks" "$mnt/ventoy/mios-oci-install.ks"
    fi
    if [[ -f "$ROOT/usr/share/mios/ventoy/mios-kickstart.cfg" && ! -s "$mnt/ventoy/mios-kickstart.cfg" ]]; then
        install -Dm0644 "$ROOT/usr/share/mios/ventoy/mios-kickstart.cfg" "$mnt/ventoy/mios-kickstart.cfg"
    fi
    menu_json "$mnt" > "$mnt/ventoy/ventoy.json"
    cmd_verify "$mnt"
    df -h --output=used,avail "$mnt" | tail -1
}

cmd_build() { # [--dry-run] IMAGE [DIR...]
    while [[ "${1:-}" == --dry-run ]]; do DRY_RUN=1; shift; done
    (( $# >= 1 )) || { usage >&2; exit 2; }
    need sfdisk mkntfs mkfs.vfat mcopy jq curl tar xzcat unshare ntfs-3g
    local img="$1" efi n v vt p1 p1_end p3 total part ar_label repo_label size_mb repo_mb
    shift
    size_mb="$(setting field.image size_mb)"
    repo_mb="$(setting field.image repo_mb)"
    ar_label="$(setting field.sysrescue ar_source_label)"
    repo_label="$(setting field.repo_partition label)"
    v="$(setting field.image ventoy_version)"
    total=$(( size_mb * 2048 ))
    p3=$(( total - START - repo_mb * 2048 ))
    p1_end=$(( p3 - VENTOY_SECTORS ))
    p1=$(( p1_end - START ))
    (( p1 > 0 && p3 > p1_end && total > p3 + START )) || die "invalid [field.image] geometry: size_mb=$size_mb repo_mb=$repo_mb"
    if (( DRY_RUN )); then
        local _e=() _req
        _req="$(setting field.image.verify required_paths)"
        for n in $(entries); do
            _e+=("$n=$(setting "field.image.files.$n" path)")
        done
        log_info "[dry-run] build $img (${size_mb} MiB, ${total} sectors, sparse; no disk/image written)"
        log_info "[dry-run] p1 start=$START size=$p1 label=$ar_label (NTFS Ventoy data)"
        log_info "[dry-run] p2 start=$p1_end size=$VENTOY_SECTORS name=VTOYEFI (Ventoy $v)"
        log_info "[dry-run] p3 start=$p3 size=$(( total - START - p3 )) label=$repo_label (${repo_mb} MiB FAT32)"
        log_info "[dry-run] memtest=$MEMTEST_PATH entries=[${_e[*]}] required=[$_req]"
        log_ok "[dry-run] build plan verified"
        return 0
    fi
    efi="$(memtest_efi)" || exit 1
    for n in $(entries); do
        fetch "$(setting "field.image.files.$n" url)" "$(setting "field.image.files.$n" sha256)" "$CACHE/files/$n"
    done
    fetch "$(setting field.image ventoy_url)/v$v/ventoy-$v-linux.tar.gz" "$(setting field.image ventoy_sha256)" "$CACHE/ventoy-$v.tar.gz"
    tar -xzf "$CACHE/ventoy-$v.tar.gz" -C "$CACHE"
    vt="$CACHE/ventoy-$v"

    rm -f "$img"; truncate -s $(( total * 512 )) "$img"
    sfdisk -q "$img" <<TABLE
label: gpt
start=$START, size=$p1, type=$DATA_GUID, name="Ventoy"
start=$p1_end, size=$VENTOY_SECTORS, type=$DATA_GUID, name="VTOYEFI", attrs="GUID:63"
start=$p3, size=$(( total - START - p3 )), type=$DATA_GUID, name="$repo_label"
TABLE
    # The same writes as Ventoy's own installer (VentoyWorker.sh) makes on a GPT drive.
    put() { dd of="$img" conv=notrunc status=none "$@"; }
    put if="$vt/boot/boot.img" bs=1 count=446
    printf '\x22' | put bs=1 seek=92
    xzcat "$vt/boot/core.img.xz" | put iflag=fullblock bs=512 count=2014 seek=34
    printf '\x23' | put bs=1 seek=17908
    xzcat "$vt/ventoy/ventoy.disk.img.xz" | put iflag=fullblock bs=512 count="$VENTOY_SECTORS" seek="$p1_end"
    head -c 16 /dev/urandom | put bs=1 seek=384
    head -c 4 /dev/urandom | put bs=1 seek=440

    part="$img.part"; rm -f "$part"
    # The boot sector records where the partition starts and the drive's geometry.
    truncate -s $(( p1 * 512 )) "$part"
    mkntfs -q -F -f -c 65536 -p "$START" -H 255 -S 63 -s 512 -L "$ar_label" "$part"
    log_info "copying the files"
    unshare --user --map-root-user --map-auto --mount bash "$SELF/${0##*/}" _fill "$part" "$efi" "$@"
    dd if="$part" of="$img" bs=1M seek=$(( START * 512 )) oflag=seek_bytes conv=notrunc,sparse status=none
    rm -f "$part"

    part="$img.part"; truncate -s $(( (total - START - p3) * 512 )) "$part"
    mkfs.vfat -F 32 -n "$repo_label" "$part" >/dev/null 2>&1
    dd if="$part" of="$img" bs=1M seek=$(( p3 * 512 )) oflag=seek_bytes conv=notrunc,sparse status=none
    rm -f "$part"
    cmd_mios "$img" "$ROOT" "${MIOS_BOOTSTRAP_REPO:-$(setting bootstrap bootstrap_repo)}"
    log_ok "$img is ready"
}

bare() { # SOURCE DIRECTORY -- DIRECTORY becomes a bare repository with one commit, on the branch the installer wants
    local source="$1" dir="$2" branch
    branch="$(setting image branch)"
    [[ -d "$source" ]] && source="file://$(cd "$source" && pwd)"
    [[ -d "$dir" ]] || git init -q --bare -b "$branch" "$dir"
    git -C "$dir" fetch -q --depth=1 "$source" "+HEAD:refs/heads/$branch" || die "cannot read $source"
    git -C "$dir" -c gc.auto=0 repack -q -a -d   # leaves exactly this commit in one pack
    git -C "$dir" prune --expire=now
    printf '%s %s\n' "$(git -C "$dir" rev-parse "$branch")" "$source"
}

cmd_mios() { # TARGET [MIOS [BOOTSTRAP]]
    (( $# >= 1 )) || { usage >&2; exit 2; }
    need git mcopy mdel sfdisk jq
    local target="$1" mios="${2:-$ROOT}" boot="${3:-$(setting bootstrap bootstrap_repo)}" label work off part
    label="$(setting field.repo_partition label)"
    if [[ -d "$target" ]]; then
        [[ "$(findmnt -no LABEL --target "$target")" == "$label" || -f "$target/RELEASE.txt" ]] \
            || die "$target is not the $label volume of a field drive"
    else
        # shellcheck disable=SC2016  # jq variable
        off="$(sfdisk -J "$target" | jq -r --arg l "$label" '.partitiontable.partitions[] | select(.name == $l) | .start')"
        [[ -n "$off" ]] || die "$target has no $label partition"
        part="$target@@$(( off * 512 ))"
    fi

    work="$CACHE/drive"
    prepare_release_repo "$work" "$mios" "$boot"
    if [[ -d "$target" ]]; then
        rm -f "$target"/repos/*/objects/pack/pack-*
        cp -rT "$work" "$target"
        sync -f "$target"
    else
        mdel -i "$part" '::/repos/MiOS.git/objects/pack/*' '::/repos/mios-bootstrap.git/objects/pack/*' 2>/dev/null || true
        mcopy -s -o -i "$part" "$work"/* ::/
    fi
    log_ok "$target now installs MiOS $(head -c 12 "$work/RELEASE.txt")"
}

prepare_release_repo() {
    local work="$1" mios="$2" boot="$3" branch r urls
    branch="$(setting image branch)"
    mkdir -p "$work/repos"
    bare "$mios" "$work/repos/MiOS.git" > "$work/RELEASE.txt"
    bare "$boot" "$work/repos/mios-bootstrap.git" >> "$work/RELEASE.txt"
    git -C "$work/repos/MiOS.git" show "$branch:usr/share/mios/mios.toml" > "$work/mios.toml"
    installer > "$work/install-mios.sh"
    # While install-mios.sh runs, Git reads the published addresses from the drive instead.
    # They are the addresses the staged sources name.
    printf '[safe]\n\tdirectory = *\n' > "$work/gitconfig"
    for r in MiOS mios-bootstrap; do
        urls="$({ cat "$work/mios.toml"
                  git -C "$work/repos/mios-bootstrap.git" grep -h -i github "$branch" -- mios.toml installation/mios-install.sh || true
                } | grep -oiE "https://github\.com/[a-z0-9-]+/$r\.git" | sort -u)" || die "the sources name no published address of $r"
        printf '[url "file://%s/repos/%s.git"]\n' "$TARGET_COPY" "$r"
        # shellcheck disable=SC2086  # one address per word
        printf '\tinsteadOf = %s\n' $urls
    done >> "$work/gitconfig"

}

cmd_publish() (
    (( $# == 5 && DRY_RUN == 0 )) || die "publish needs a real image, archive, fresh output and both local repositories"
    [[ -f "$2" && ! -e "$3" && ! -L "$3" && -d "$4" && -d "$5" ]] || die "invalid Field release inputs"
    need git cosign
    work="$(mktemp -d "${TMPDIR:-/tmp}/mios-publish.XXXXXXXX")" || exit 1
    [[ -d "$work" && "$work" == */mios-publish.???????? ]] || die "invalid release scratch"
    readonly work
    trap 'rm -rf -- "$work"' EXIT
    prepare_release_repo "$work" "$4" "$5"
    "$ROOT/tools/lib/miosd.sh" mios-cosign-publish --image "$1" --field-release "$work" "$2" "$3"
)

installer() { # what a person runs on a fresh Fedora Server
    sed "s|@@COPY@@|$TARGET_COPY|g; s|@@LABEL@@|$(setting field.repo_partition label)|g" <<'INSTALLER'
#!/bin/bash
# Installs the MiOS on this drive on top of a fresh Fedora Server:
#   sudo mount -L @@LABEL@@ /mnt && sudo bash /mnt/install-mios.sh
# It asks before it changes the system, and it needs the internet for packages.
set -euo pipefail
[ "$(id -u)" = 0 ] || { echo "Run this with sudo."; exit 1; }
drive="$(cd "$(dirname "$(readlink -f "$0")")" && pwd)"
command -v git >/dev/null || dnf -y install git
mkdir -p @@COPY@@
cp -r "$drive/repos" "$drive/gitconfig" @@COPY@@/
export GIT_CONFIG_SYSTEM=@@COPY@@/gitconfig
branch="$(git -C @@COPY@@/repos/mios-bootstrap.git symbolic-ref --short HEAD)"
mkdir -p @@COPY@@/mios-bootstrap
git --git-dir=@@COPY@@/repos/mios-bootstrap.git --work-tree=@@COPY@@/mios-bootstrap checkout -f "$branch" -- .
exec bash @@COPY@@/mios-bootstrap/installation/mios-install.sh fedora
INSTALLER
}

while [[ "${1:-}" == --dry-run ]]; do DRY_RUN=1; shift; done
case "${1:-}" in
    memtest) shift; cmd_memtest "$@" ;;
    build)   shift; cmd_build "$@" ;;
    mios)    shift; cmd_mios "$@" ;;
    publish) shift; cmd_publish "$@" ;;
    verify)  shift; cmd_verify "$@" ;;
    _fill)   shift; cmd_fill "$@" ;;
    _menu)   shift; menu_json "$@" ;;
    -h|--help) usage ;;
    *) usage >&2; exit 2 ;;
esac
