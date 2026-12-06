#!/usr/bin/env bash
# AI-hint: Builds MiOS-Field images as an ordinary user: `memtest` (small UEFI memory test), `toolkit` (the MediCat-like repair tools of [field.toolkit], fetched, checked and laid out), `installer` (the MiOS ISO: the image live, and its installer), `xbox` (MiOS-Xbox: Windows 11 from Microsoft's own ESD, set up from [windows.xbox], asks which disk before it erases anything), `plan` (what fits on the drive), `build` (the whole Ventoy drive, after a size plan against [field.image].size_mb) and `mios` (replace only the MiOS sources on a drive or image). Settings: mios.toml [field.*], [boot.grub.theme], [bootc_install].
# AI-related: usr/share/mios/mios.toml, installation/mios-common.sh, tests/test-usb-format.py, tests/test-field-toolkit.py, tests/test-field-installer.py, tests/test-mios-xbox-field-media.py, usr/lib/dracut/modules.d/90mios-live/module-setup.sh, usr/libexec/mios/mios-field-install, usr/libexec/mios/win/xbox/field_media.py, usr/share/mios/ventoy/ventoy.json
set -euo pipefail

SELF="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="${MIOS_ROOT:-$(cd "$SELF/.." && pwd)}"
_MIOS_REPO_ROOT="$ROOT/usr/share/mios"
. "$SELF/mios-common.sh"
export PATH="$PATH:/usr/sbin" MTOOLS_SKIP_CHECK=1
CACHE="${MIOS_FIELD_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/mios/field}"
START=2048            # first partition, in 512-byte sectors
CLUSTER=65536         # cluster size of the drive's NTFS volume (mkntfs -c below): every file takes whole clusters
VENTOY_SECTORS=65536  # Ventoy's own partition has this fixed size
DATA_GUID=EBD0A0A2-B9E5-4433-87C0-68B6B72699C7
MEMTEST_PATH="Live_Operating_Systems/Memtest86+.efi"
TARGET_COPY=/root/mios-field-drive   # the gitconfig maps the published addresses to a copy of the volume here
LIVE=/run/mios-live                  # where the live MiOS mounts its medium (90mios-live)
XBOX_MEDIA="$ROOT/usr/libexec/mios/win/xbox/field_media.py"
# The Python side reads the same SSOT: this tree's mios.toml as the vendor layer, then /etc and the user's own.
export MIOS_VENDOR_TOML="${MIOS_VENDOR_TOML:-$_MIOS_REPO_ROOT/mios.toml}" MIOS_VENDOR_TOML_D="${MIOS_VENDOR_TOML_D:-$ROOT/usr/lib/mios/mios.d}" 

usage() {
    cat <<USAGE
Usage: ${0##*/} COMMAND ...

  memtest IMAGE [FILE...]    Small image that starts Memtest86+ on a UEFI machine (Secure
                             Boot off). FILE... is copied next to it, for example
                             instructions. Memtest86+ saves its reports there too.
  toolkit DIR                The tools of mios.toml [field.toolkit.tools.*]: fetched from
                             their publishers, checked, and laid out in DIR as on the drive,
                             with $(mios_ssot_value field.toolkit readme Toolkit.txt). Shows the size plan of the whole drive.
  installer ISO [IMAGE]      The MiOS ISO: starts the image live and installs it on a disk
                             the person picks and confirms. IMAGE is in this user's podman
                             store; the default is [field.installer].image ([image].local_tag,
                             what 'just build' makes). ISO may be the file on a mounted drive.
  xbox ISO                   MiOS-Xbox: Windows 11 from Microsoft's own download, set up
                             from mios.toml [windows.xbox]. It lists the disks and erases
                             only the one a person picks and confirms by typing.
  plan [DIR...]              What the drive holds and the space left; fails when less than
                             [field.image].reserve_mb would stay free.
  build IMAGE [DIR...]       The field drive: Ventoy, the start entries in mios.toml
                             [field.image.files.*] (downloaded, or made by the command their
                             `build` names), the memory test, the toolkit and MiOS sources.
                             The content of each DIR is copied to the drive.
  mios TARGET [MIOS [BOOTSTRAP]]
                             Replace only the MiOS sources. TARGET is an image, or the mounted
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

opt() { mios_ssot_value "$1" "$2"; }   # SECTION KEY -- a setting that may be empty
optional() { mios_ssot_value "$@"; }   # SECTION KEY [DEFAULT] -- may be empty

# Text that goes between single quotes in a GRUB menu or a theme.
plain() { # WHAT TEXT
    [[ "$2" != *[\'\"\$\\\`]* ]] || die "$1 may not contain quotes, \$, \\ or backquotes: $2"
    printf '%s\n' "$2"
}

fetch() { # URL SHA256 FILE -- download once; a file with a wrong checksum is never kept
    local url="$1" sum="$2" file="$3"
    if [[ ! -f "$file" ]]; then
        mkdir -p "$(dirname "$file")"
        log_info "downloading $url"
        curl -fsSL --retry 3 -A curl -o "$file.part" "$url" || die "download failed: $url"
        sha256sum --status -c - <<<"$sum  $file.part" || { rm -f "$file.part"; die "wrong checksum: $url"; }
        mv "$file.part" "$file"
    fi
    sha256sum --status -c - <<<"$sum  $file" || die "wrong checksum: $file (delete it and try again)"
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

cmd_xbox() { # ISO
    (( $# == 1 )) || { usage >&2; exit 2; }
    need curl python3 wimlib-imagex xorriso
    local iso="$1" dir="$CACHE/xbox" esd sha edition layout media pe setup inst install stage pin ver from repo zip build
    mkdir -p "$dir"
    # Microsoft's catalog names the ESD and its sha256; the settings must agree with it before anything is fetched
    fetch "$(setting field.xbox catalog_url)" "$(setting field.xbox catalog_sha256)" "$dir/catalog-$(setting field.xbox catalog_sha256 | head -c 12).xml"
    python3 "$XBOX_MEDIA" catalog "$dir/catalog-$(setting field.xbox catalog_sha256 | head -c 12).xml" || die "the Windows download is not the one Microsoft's catalog lists"
    sha="$(setting field.xbox esd_sha256)"; esd="$dir/windows-${sha:0:12}.esd"
    fetch "$(setting field.xbox esd_url)" "$sha" "$esd"
    layout="$(python3 "$XBOX_MEDIA" layout "$esd")" || die "$esd is not Microsoft's Windows ESD"
    read -r media pe setup inst <<<"$layout"
    edition="$(setting windows.xbox.source edition)"
    install="$dir/install-${sha:0:12}-$edition-$(setting field.xbox compress | tr -c 'A-Za-z0-9\n' _).esd"
    if [[ ! -f "$install" ]]; then
        log_info "packing the $edition edition (once; this takes a while)"
        rm -f "$install.part"
        wimlib-imagex export "$esd" "$inst" "$install.part" --solid --recompress \
            --compress="$(setting field.xbox compress)" --threads="$(setting field.xbox threads)" >/dev/null
        mv "$install.part" "$install"
    fi
    pin="$(setting field.xbox cursor_pin)"; ver="$(setting "$pin" version)"
    zip="$dir/$(setting "$pin.assets.windows" name)"
    from="$(setting "$pin" repository_from)"; repo="$(setting "${from%.*}" "${from##*.}")"
    fetch "https://github.com/$repo/releases/download/$(setting "$pin" tag_prefix)$ver/$(setting "$pin.assets.windows" name)" \
        "$(setting "$pin.assets.windows" sha256)" "$zip"

    stage="$dir/stage"; rm -rf "$stage"; mkdir -p "$stage"
    wimlib-imagex apply "$esd" "$media" "$stage" --no-acls >/dev/null
    rm -f "$stage/sources/install.wim" "$stage/sources/install.esd" "$stage/autounattend.xml"; mkdir -p "$stage/sources"
    wimlib-imagex export "$esd" "$pe" "$stage/sources/boot.wim" --compress=LZX >/dev/null
    wimlib-imagex export "$esd" "$setup" "$stage/sources/boot.wim" --compress=LZX --boot >/dev/null
    ln -f "$install" "$stage/sources/install.esd" 2>/dev/null || cp "$install" "$stage/sources/install.esd"
    build="$(wimlib-imagex info "$esd" "$inst" | sed -n 's/^Build: *//p;s/^Service Pack Build: *//p' | paste -sd. -)"
    python3 "$XBOX_MEDIA" render --out "$stage" --cursor-zip "$zip" --windows-build "$build" || die "the MiOS part of MiOS-Xbox could not be made"
    # install.esd is larger than 4 GiB: ISO level 3 stores it in several extents, which Windows' CD file system reads
    rm -f "$iso.part"
    xorriso -as mkisofs -quiet -iso-level 3 -J -joliet-long -V "$(setting windows.xbox.build iso_label)" \
        -b boot/etfsboot.com -no-emul-boot -boot-load-size 8 -hide boot.catalog \
        -eltorito-alt-boot -e efi/microsoft/boot/efisys.bin -no-emul-boot \
        -o "$iso.part" "$stage"
    mv "$iso.part" "$iso"
    rm -rf "$stage"
    log_ok "$iso: Windows $build $edition from Microsoft, MiOS from $([[ "$(git -C "$ROOT" rev-parse --show-toplevel 2>/dev/null)" == "$ROOT" ]] && git -C "$ROOT" rev-parse --short HEAD || echo "this tree") ($(( $(stat -c %s "$iso") / 1048576 )) MB)"
}

# The start entries of the drive: one name per [field.image.files.NAME] table.
entries() { tables field.image.files; }
# The tools: one name per [field.toolkit.tools.NAME] table; what was left out, per [field.toolkit.left_out.NAME].
tools() { tables field.toolkit.tools; }
keys() { # SECTION -- the key names of [SECTION], in their order in mios.toml
    sed -n "/^\[${1//./\\.}\]/,/^\[/s/^\([a-z0-9_]*\)[[:space:]]*=.*/\1/p" "$_MIOS_REPO_ROOT/mios.toml"
}
tables() { # PREFIX -- the NAMEs of the [PREFIX.NAME] tables, in their order in mios.toml
    sed -n "s/^\[${1//./\\.}\.\([a-z0-9_]*\)\].*/\1/p" "$_MIOS_REPO_ROOT/mios.toml"
}

menu_json() { # DIR -- Ventoy's settings for the files that are in DIR
    local n titles=()
    for n in $(entries); do
        titles+=("/$(setting "field.image.files.$n" path)" "$(setting "field.image.files.$n" title)")
    done
    for n in $(tools); do
        [[ "$(setting "field.toolkit.tools.$n" platform)" == boot ]] || continue
        titles+=("/$(setting "field.toolkit.tools.$n" path)" "$(setting "field.toolkit.tools.$n" menu)")
    done
    titles+=("/$MEMTEST_PATH" "Memory test (Memtest86+, Secure Boot off)")
    # shellcheck disable=SC2016  # jq variables
    jq -n --arg theme "$([[ -f "$1/ventoy/theme/uefi/theme.txt" ]] && echo /ventoy/theme/uefi/theme.txt)" '
        {control: [{VTOY_DEFAULT_MENU_MODE: "0"}, {VTOY_WIN11_BYPASS_CHECK: "1"}],
         menu_alias: [$ARGS.positional as $a | range(0; $a | length; 2) | {image: $a[.], alias: $a[. + 1]}]}
        + if $theme == "" then {} else {theme: {file: $theme}} end' --args "${titles[@]}"
}

# ---- The toolkit: [field.toolkit] ------------------------------------------------------

mb_used() { # PATH... -- MB the files take on the drive (whole clusters)
    find "$@" -type f -printf '%s\n' | awk -v c="$CLUSTER" '
        { n += int(($1 + c - 1) / c) } END { printf "%d\n", int((n * c + 1048575) / 1048576) }'
}

package_version() { # IMAGE PACKAGE -- version of PACKAGE in the package list inside the start entry IMAGE
    local img="$1" list="$CACHE/toolkit/$1.packages"
    if [[ ! -s "$list" ]]; then
        need 7z
        get_file "$img" >&2
        mkdir -p "$(dirname "$list")"
        7z e -so "$CACHE/files/$img" "$(setting "field.image.files.$img" packages)" > "$list.part" 2>/dev/null \
            && [[ -s "$list.part" ]] || { rm -f "$list.part"; die "$img has no package list $(opt "field.image.files.$img" packages)"; }
        mv "$list.part" "$list"
    fi
    # "name 1:2.3-4": epoch and package release are not part of the version
    awk -v p="$2" '$1 == p { v = $2; sub(/^[0-9]+:/, "", v); sub(/-[^-]*$/, "", v); print v; exit }' "$list"
}

get_file() { # NAME -- the start entry [field.image.files.NAME] in the cache
    fetch "$(setting "field.image.files.$1" url)" "$(setting "field.image.files.$1" sha256)" "$CACHE/files/$1"
}

stage_tool() { # NAME STAGE -- fetch, check and unpack one tool into STAGE; prints the MB it takes
    local n="$1" stage="$2" t="field.toolkit.tools.$1" kind path url file out raw src dest v got pat mb max
    local -a pats
    kind="$(setting "$t" unpack)"; path="$(setting "$t" path)"; v="$(setting "$t" version)"
    setting "$t" licence >/dev/null
    if [[ "$kind" == in_image ]]; then
        got="$(package_version "$(setting "$t" in_image)" "$(setting "$t" package)")" || exit 1
        [[ -n "$got" ]] || die "$n: $(setting "$t" in_image) has no package $(setting "$t" package)"
        [[ "$got" == "$v" ]] || die "$n: $(setting "$t" in_image) holds version $got, [$t].version is $v"
        echo 0; return
    fi
    url="$(setting "$t" url)"
    file="$CACHE/toolkit/$n/${url##*/}"
    fetch "$url" "$(setting "$t" sha256)" "$file" >&2
    out="$CACHE/toolkit/unpack/$n"; raw="$CACHE/toolkit/raw/$n"
    rm -rf "$out" "$raw"; mkdir -p "$out" "$raw"
    dest="$out/$path"
    case "$kind" in
        copy)
            mkdir -p "$(dirname "$dest")"; cp "$file" "$dest" ;;
        zip)
            unzip -q "$file" -d "$raw" || die "$n: cannot unpack $file"
            src="$raw/$(opt "$t" zip_root)"
            [[ -d "$src" ]] || die "$n: $file has no folder $(opt "$t" zip_root)"
            read -ra pats <<<"$(opt "$t" exclude)"
            for pat in "${pats[@]}"; do find "$src" -path "$src/$pat" -prune -exec rm -rf {} +; done
            find "$src" -type d -empty -delete
            mkdir -p "$dest"; cp -rT "$src" "$dest"
            [[ -f "$dest/$(setting "$t" check)" ]] || die "$n: $(setting "$t" check) is not in $file" ;;
        nsis)
            # A PortableApps.com installer is an NSIS archive: unpacked, never run.
            need 7z
            7z x -tNsis -y -bso0 -bsp0 -o"$raw" "$file" >/dev/null || die "$n: cannot unpack $file"
            rm -rf "$raw"/'$'* "$raw/[NSIS].nsi"
            src="$raw/$(mios_ssot_value "$t" appinfo App/AppInfo/appinfo.ini)"
            [[ -f "$src" ]] || die "$n: $file is not a PortableApps.com package (no ${src#"$raw/"})"
            got="$(tr -d '\r' < "$src" | sed -n 's/^DisplayVersion=//p')"
            [[ "$got" == "$v" ]] || die "$n: $file holds version $got, [$t].version is $v"
            mkdir -p "$dest"; cp -rT "$raw" "$dest" ;;
        *) die "[$t].unpack = $kind: not one of nsis, zip, copy, in_image" ;;
    esac
    rm -rf "$raw"
    mb="$(mb_used "$out")"; max="$(setting "$t" size_mb)"
    (( mb <= max )) || die "$n takes $mb MB on the drive, more than [$t].size_mb = $max"
    cp -rT "$out" "$stage"; rm -rf "$out"
    echo "$mb"
}

readme() { # -- the drive's list of tools, by category, and what was left out
    local c n t title where
    title="$(setting field.toolkit title)"
    printf '%s\n%s\n' "$title" "${title//?/=}"
    for c in $(keys field.toolkit.categories); do
        printf '\n%s\n' "$(setting field.toolkit.categories "$c")"
        for n in $(tools); do
            t="field.toolkit.tools.$n"
            [[ "$(setting "$t" category)" == "$c" ]] || continue
            where="$(setting "$t" path)"; [[ "$where" != . ]] || where="the top of the drive"
            printf '  %s\n      %s %s, %s. %s\n' "$(setting "$t" menu)" "$(setting "$t" name)" "$(setting "$t" version)" \
                "$(setting "$t" licence)" "$where"
        done
    done
    printf '\nLeft out\n'
    for n in $(tables field.toolkit.left_out); do
        printf '  %s: %s\n' "$(setting "field.toolkit.left_out.$n" name)" "$(setting "field.toolkit.left_out.$n" reason)"
    done
    [[ "$(opt field.toolkit.winpe built)" == true ]] || printf '  Windows PE: %s\n' "$(setting field.toolkit.winpe reason)"
}

toolkit() { # STAGE -- every tool laid out in STAGE as on the drive; fails over [field.toolkit].budget_mb
    need curl unzip find awk
    local stage="$1" n c mb total=0 budget d hold
    mkdir -p "$stage"
    [[ -z "$(ls -A "$stage")" ]] || die "$stage is not empty"
    for n in $(tools); do
        c="$(setting "field.toolkit.tools.$n" category)"
        [[ -n "$(opt field.toolkit.categories "$c")" ]] || die "[field.toolkit.tools.$n].category = $c is not in [field.toolkit.categories]"
        mb="$(stage_tool "$n" "$stage")" || exit 1
        printf '  %-28s %6s MB\n' "$n" "$mb" >&2
        total=$(( total + mb ))
    done
    # Ventoy lists every ISO, WIM, IMG, VHD and EFI file on the drive: it skips the
    # folders without a start entry.
    for d in "$stage"/*/; do
        [[ -d "$d" ]] || continue
        hold=""
        for n in $(tools); do
            [[ "$(setting "field.toolkit.tools.$n" platform)" == boot && "$(setting "field.toolkit.tools.$n" path)/" == "$(basename "$d")/"* ]] && hold=1
        done
        [[ -n "$hold" ]] || : > "$d/.ventoyignore"
    done
    readme > "$stage/$(setting field.toolkit readme)"
    total="$(mb_used "$stage")"; budget="$(setting field.toolkit budget_mb)"
    printf '  %-28s %6s MB of [field.toolkit].budget_mb = %s\n' "toolkit" "$total" "$budget" >&2
    (( total <= budget )) || die "the toolkit takes $total MB, more than [field.toolkit].budget_mb = $budget"
}


plan() { # MEMTEST_EFI|- DIR... -- what goes on the drive's big volume; fails when it does not fit [field.image].size_mb
    local efi="$1" n f mb sum=0 room reserve total p3 p1_end p1
    shift
    read -r total p3 p1_end p1 < <(geometry)
    row() { printf '  %-56s %6s MB\n' "$1" "$2" >&2; sum=$(( sum + $2 )); }
    log_info "size plan of the $(setting field.image size_mb) MB drive"
    for n in $(entries); do
        f="$CACHE/files/$n"
        if [[ -f "$f" ]]; then mb="$(mb_used "$f")"; else mb="$(setting "field.image.files.$n" size_mb)"; fi
        row "$(setting "field.image.files.$n" path)" "$mb"
    done
    [[ "$efi" == - ]] || row "$MEMTEST_PATH" "$(mb_used "$efi")"
    for f in "$@"; do row "$f" "$(mb_used "$f")"; done
    reserve="$(setting field.toolkit reserve_mb)"
    row "free, [field.toolkit].reserve_mb" "$reserve"
    room=$(( p1 / 2048 ))
    printf '  %-56s %6s MB of %s MB\n' "together" "$sum" "$room" >&2
    (( sum <= room )) || die "the drive needs $sum MB and its $(setting field.image label) volume holds $room MB: take something out of mios.toml [field.*]"
}

cmd_toolkit() { # DIR
    (( $# == 1 )) || { usage >&2; exit 2; }
    local efi
    efi="$CACHE/memtest-$(setting field.memtest version)/memtest.efi"
    [[ -f "$efi" ]] || efi=-
    toolkit "$1"
    plan "$efi" "$1"
    log_ok "$1: the toolkit, $(mb_used "$1") MB"
}


menu_json() { # DIR -- Ventoy's settings for the files that are in DIR
    local n titles=() theme=""
    for n in $(entries); do
        titles+=("/$(setting "field.image.files.$n" path)" "$(setting "field.image.files.$n" title)")
    done
    for n in $(tools); do
        [[ "$(setting "field.toolkit.tools.$n" platform)" == boot ]] || continue
        titles+=("/$(setting "field.toolkit.tools.$n" path)" "$(setting "field.toolkit.tools.$n" menu)")
    done
    titles+=("/$MEMTEST_PATH" "Memory test (Memtest86+, Secure Boot off)")
    if [[ -f "$1/ventoy/theme/uefi/theme.txt" ]]; then theme=/ventoy/theme/uefi/theme.txt
    elif [[ -f "$1/ventoy/theme/mios/theme.txt" ]]; then theme=/ventoy/theme/mios/theme.txt; fi
    # shellcheck disable=SC2016  # jq variables
    jq -n --arg theme "$theme" '
        {control: [{VTOY_DEFAULT_MENU_MODE: "0"}, {VTOY_WIN11_BYPASS_CHECK: "1"}],
         menu_alias: [$ARGS.positional as $a | range(0; $a | length; 2) | {image: $a[.], alias: $a[. + 1]}]}
        + if $theme == "" then {} else {theme: {file: $theme}} end' --args "${titles[@]}"
}

# Runs in a private user and mount namespace, where an ordinary user may mount the NTFS file.
cmd_fill() { # PARTITION_FILE MEMTEST_EFI [DIR...]
    local part="$1" efi="$2" mnt n d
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
    mkdir -p "$mnt/$(dirname "$MEMTEST_PATH")" "$mnt/ventoy"
    cp "$efi" "$mnt/$MEMTEST_PATH"
    if [[ "$(optional boot.grub.theme enabled true)" == true ]]; then
        mkdir -p "$mnt/ventoy/theme/mios"
        grub_theme > "$mnt/ventoy/theme/mios/theme.txt"
    fi
    menu_json "$mnt" > "$mnt/ventoy/ventoy.json"
    df -h --output=used,avail "$mnt" | tail -1
    (( $(df -m --output=avail "$mnt" | tail -1) >= $(setting field.toolkit reserve_mb) )) \
        || die "less than [field.toolkit].reserve_mb = $(setting field.toolkit reserve_mb) MB is left free on the drive"
}

cmd_build() { # IMAGE [DIR...]
    (( $# >= 1 )) || { usage >&2; exit 2; }
    need sfdisk mkntfs mkfs.vfat mcopy jq curl tar xzcat unshare ntfs-3g
    local img="$1" efi n b v vt p1 p1_end p3 total part kit="$CACHE/toolkit/drive"
    shift
    efi="$(memtest_efi)" || exit 1
    for n in $(entries); do entry_file "$n" >/dev/null; done
    log_info "the toolkit"
    rm -rf "$kit"
    toolkit "$kit"
    plan "$efi" "$kit" "$@"
    v="$(setting field.image ventoy_version)"
    fetch "$(setting field.image ventoy_url)/v$v/ventoy-$v-linux.tar.gz" "$(setting field.image ventoy_sha256)" "$CACHE/ventoy-$v.tar.gz"
    tar -xzf "$CACHE/ventoy-$v.tar.gz" -C "$CACHE"
    vt="$CACHE/ventoy-$v"

    read -r total p3 p1_end p1 < <(geometry)
    rm -f "$img"; truncate -s $(( total * 512 )) "$img"
    sfdisk -q "$img" <<TABLE
label: gpt
start=$START, size=$p1, type=$DATA_GUID, name="Ventoy"
start=$p1_end, size=$VENTOY_SECTORS, type=$DATA_GUID, name="$(setting field.image ventoy_efi_label)", attrs="GUID:63"
start=$p3, size=$(( total - START - p3 )), type=$DATA_GUID, name="$(setting field.repo_partition label)"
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
    mkntfs -q -F -f -c 65536 -p "$START" -H 255 -S 63 -s 512 -L "$(setting field.image label)" "$part" 2>/dev/null
    log_info "copying the files"
    unshare --user --map-root-user --map-auto --mount bash "$SELF/${0##*/}" _fill "$part" "$efi" "$kit" "$@"
    dd if="$part" of="$img" bs=1M seek=$(( START * 512 )) oflag=seek_bytes conv=notrunc,sparse status=none
    rm -f "$part"

    part="$img.part"; truncate -s $(( (total - START - p3) * 512 )) "$part"
    mkfs.vfat -F 32 -n "$(setting field.repo_partition label)" "$part" >/dev/null 2>&1
    dd if="$part" of="$img" bs=1M seek=$(( p3 * 512 )) oflag=seek_bytes conv=notrunc,sparse status=none
    rm -f "$part"
    cmd_mios "$img"
    log_ok "$img is ready"
}

# ---------------------------------------------------------------------------------------------
# The drive's space

geometry() { # -> TOTAL P3 P1_END P1, in 512-byte sectors
    local total p3 p1_end
    total=$(( $(setting field.image size_mb) * 2048 ))
    p3=$(( total - START - $(setting field.image repo_mb) * 2048 ))
    p1_end=$(( p3 - VENTOY_SECTORS ))
    printf '%s %s %s %s\n' "$total" "$p3" "$p1_end" $(( p1_end - START ))
}

# The file of start entry NAME: downloaded and checked, or made by its `build` command.
entry_file() { # NAME -> path
    local n="$1" file="$CACHE/files/$1" b
    b="$(optional "field.image.files.$n" build)"
    if [[ -n "$b" ]]; then
        case "$b" in
            installer) [[ -f "$file" ]] || cmd_installer "$file" >&2 ;;
            xbox)      [[ -f "$file" ]] || { mkdir -p "$CACHE/files"; cmd_xbox "$file" >&2; } ;;
            *) die "[field.image.files.$n].build names no command of ${0##*/}: $b" ;;
        esac
    else
        fetch "$(setting "field.image.files.$n" url)" "$(setting "field.image.files.$n" sha256)" "$file" >&2
    fi
    printf '%s\n' "$file"
}

# Prints what goes on the drive's big volume and what stays free. False when less than
# [field.image].reserve_mb would stay free. NTFS itself takes about 1% (MFT, log, bitmap).
budget() { # MEMTEST_EFI [DIR...] -- a start entry not made yet counts as missing
    local efi="$1" n f size used=0 cap reserve free missing=0 total p3 p1_end p1 d
    shift
    read -r total p3 p1_end p1 < <(geometry)
    cap=$(( p1 * 512 * 99 / 100 ))
    reserve=$(( $(setting field.image reserve_mb) * 1048576 ))
    for n in $(entries); do
        f="$CACHE/files/$n"
        if [[ -f "$f" ]]; then size=$(stat -c %s "$f"); else size=0; missing=1; fi
        used=$(( used + size ))
        printf '  %-56s %8s MiB%s\n' "$(setting "field.image.files.$n" path)" $(( size / 1048576 )) "$([[ -f "$f" ]] || echo '  (not made yet)')"
    done
    size=$(stat -c %s "$efi" 2>/dev/null || echo 0); used=$(( used + size ))
    printf '  %-56s %8s MiB\n' "$MEMTEST_PATH" $(( size / 1048576 ))
    for d in "$@"; do
        size=$(du -sb "$d" | cut -f1); used=$(( used + size ))
        printf '  %-56s %8s MiB\n' "$d/" $(( size / 1048576 ))
    done
    free=$(( cap - used ))
    printf '  %-56s %8s MiB of %s MiB; %s MiB stay free (at least %s MiB)\n' "together" \
        $(( used / 1048576 )) $(( cap / 1048576 )) $(( free / 1048576 )) $(( reserve / 1048576 ))
    (( missing == 0 )) || log_warn "a start entry is not made yet: the plan is not complete"
    (( free >= reserve ))
}

cmd_plan() { # [DIR...]
    local efi
    efi="$CACHE/memtest-$(setting field.memtest version)/memtest.efi"
    budget "$efi" "$@"
}

# ---------------------------------------------------------------------------------------------
# The MiOS installer ISO

color() { # VALUE -- a [colors] token or #RRGGBB
    local v="$1"
    [[ "$v" == \#* ]] || v="$(setting colors "$v")"
    [[ "$v" =~ ^#[0-9A-Fa-f]{6}$ ]] || die "not a colour: $1"
    printf '%s\n' "$v"
}

# The MiOS boot menu theme of [boot.grub.theme] with the font built into the signed GRUB (and
# Ventoy's), which also loads under Secure Boot. Same layout as `mios-gen render-grub`.
grub_theme() {
    local t=boot.grub.theme font px left top width height bar title hint
    font="$(plain "[$t].builtin_font" "$(setting $t builtin_font)")"
    title="$(plain "[$t].title" "$(setting $t title)")"
    hint="$(plain "[$t].hint" "$(setting $t hint)")"
    px="${font##* }"; [[ "$px" =~ ^[0-9]+$ ]] || px=16
    top="$(setting $t menu_top_pct)"; width="$(setting $t menu_width_pct)"; height="$(setting $t menu_height_pct)"
    left=$(( (100 - width) / 2 )); bar=$(( top + height + 3 )); (( bar <= 88 )) || bar=88
    cat <<THEME
# AI-hint: MiOS boot menu theme of the field drive, generated by installation/field-image.sh from mios.toml [boot.grub.theme] and [colors]; edit the SSOT.
title-text: ""
desktop-color: "$(color "$(setting $t background)")"
message-font: "$font"
message-color: "$(color "$(setting $t foreground)")"
terminal-font: "$font"

+ label {
	left = 0
	top = $(( top > 20 ? top - 16 : 4 ))%
	width = 100%
	height = $(( px * 2 ))
	align = "center"
	text = "$title"
	font = "$font"
	color = "$(color "$(setting $t foreground)")"
}
+ boot_menu {
	left = $left%
	top = $top%
	width = $width%
	height = $height%
	item_font = "$font"
	item_color = "$(color "$(setting $t item)")"
	selected_item_font = "$font"
	selected_item_color = "$(color "$(setting $t selected)")"
	item_height = $(( px * 2 ))
	item_padding = $(( px / 2 ))
	item_spacing = $(( px / 3 ))
	icon_width = 0
	icon_height = 0
	item_icon_space = 0
	scrollbar = false
}
+ progress_bar {
	id = "__timeout__"
	left = $left%
	top = $bar%
	width = $width%
	height = $(( px * 2 ))
	font = "$font"
	text = "@TIMEOUT_NOTIFICATION_LONG@"
	text_color = "$(color "$(setting $t foreground)")"
	fg_color = "$(color "$(setting $t accent)")"
	bg_color = "$(color "$(setting $t background)")"
	border_color = "$(color "$(setting $t muted)")"
}
+ label {
	left = 0
	top = 92%
	width = 100%
	height = $(( px * 2 ))
	align = "center"
	text = "$hint"
	font = "$font"
	color = "$(color "$(setting $t muted)")"
}
THEME
}

installer_image() { optional field.installer image "$(setting image local_tag)"; }

# The image's own kernel arguments (usr/lib/bootc/kargs.d, x86_64), less [field.installer].drop_kargs,
# plus [field.installer].kargs, each once, in order.
live_kargs() { # KARGS_DIR
    python3 -I - "$1" "$(optional field.installer drop_kargs)" "$(optional field.installer kargs)" <<'PY'
import glob, os, sys, tomllib
kdir, drop, extra = sys.argv[1], sys.argv[2].split(), sys.argv[3].split()
out = []
for f in sorted(glob.glob(os.path.join(kdir, "*.toml"))):
    with open(f, "rb") as fh:
        t = tomllib.load(fh)
    arch = t.get("match-architectures")
    if arch and "x86_64" not in arch:
        continue
    out += [k for k in t.get("kargs", []) if k.split("=", 1)[0] not in drop]
seen = []
for k in out + extra:
    if k not in seen:
        seen.append(k)
print(" ".join(seen))
PY
}

# Everything of the ISO that is text: the start menu, its theme, and the installer the live
# system gets (its program, its settings, the service that starts it on install_title).
cmd_render() { # ISO_TREE KARGS_DIR IMAGE
    local tree="$1" kdir="$2" image="$3" vol kargs root ram live install
    vol="$(setting field.installer volume_id)"
    [[ "$vol" =~ ^[A-Z0-9_-]{1,32}$ ]] || die "[field.installer].volume_id must be 1 to 32 of A-Z 0-9 _ -: $vol"
    kargs="$(live_kargs "$kdir")" || die "cannot read the image's kernel arguments"
    ram="$(setting field.installer ram)"
    live="$(plain "[field.installer].live_title" "$(setting field.installer live_title)")"
    install="$(plain "[field.installer].install_title" "$(setting field.installer install_title)")"
    root="$tree/mios-live/root"
    mkdir -p "$tree/EFI/BOOT" "$tree/boot/grub2/themes/mios" "$root/usr/libexec/mios" "$root/etc/mios" \
        "$root/etc/systemd/system/multi-user.target.wants"
    {
        printf 'set default=0\nset timeout=%s\n' "$(setting boot.grub timeout_s)"
        printf "search --no-floppy --set=root --label '%s'\n" "$vol"
        if [[ "$(optional boot.grub.theme enabled true)" == true ]]; then
            printf 'set gfxmode=%s\nset gfxpayload=keep\nterminal_output gfxterm\n' "$(setting boot.grub.theme builtin_font_gfxmode)"
            # shellcheck disable=SC2016  # GRUB's variable
            printf 'set theme=($root)/boot/grub2/themes/mios/theme.txt\n'
        fi
        printf "menuentry '%s' --class mios {\n" "$live"
        printf '\tlinux /images/pxeboot/vmlinuz root=live:CDLABEL=%s rd.mios.live.ram=%s %s\n' "$vol" "$ram" "$kargs"
        printf '\tinitrd /images/pxeboot/initrd.img\n}\n'
        printf "menuentry '%s' --class mios {\n" "$install"
        printf '\tlinux /images/pxeboot/vmlinuz root=live:CDLABEL=%s rd.mios.live.ram=%s %s %s\n' "$vol" "$ram" "$kargs" "$(setting field.installer install_kargs)"
        printf '\tinitrd /images/pxeboot/initrd.img\n}\n'
    } > "$tree/EFI/BOOT/grub.cfg"
    if [[ "$(optional boot.grub.theme enabled true)" == true ]]; then
        grub_theme > "$tree/boot/grub2/themes/mios/theme.txt"
    else
        rmdir "$tree/boot/grub2/themes/mios"
    fi

    cp "$ROOT/usr/libexec/mios/mios-field-install" "$root/usr/libexec/mios/mios-field-install"
    {
        printf '# Rendered by installation/field-image.sh from mios.toml [field.installer] and [bootc_install].\n'
        printf 'MIOS_FIELD_IMAGE=%q\n' "$image"
        printf 'MIOS_FIELD_UPDATE_REF=%q\n' "$(optional field.installer update_ref "$(setting image ref)")"
        printf 'MIOS_FIELD_FS=%q\n' "$(setting bootc_install root_fs_type)"
        printf 'MIOS_FIELD_MIN_GIB=%q\n' $(( $(setting bootc_install root_min_gb) + $(optional bootc_install root_padding_gb 0) ))
        printf 'MIOS_FIELD_BOUND_IMAGES=%q\n' "$(setting bootc_install bound_images)"
        printf 'MIOS_FIELD_STORE=%q\nMIOS_FIELD_MEDIUM=%q\n' "$LIVE/store" "$LIVE/iso"
    } > "$root/etc/mios/field-install.env"
    cat > "$root/etc/systemd/system/mios-field-install.service" <<'UNIT'
# The field drive's "Install MiOS" start entry (mios.field.install=<console>, 1 = tty1).
[Unit]
Description=Install MiOS from the field drive
ConditionKernelCommandLine=mios.field.install
After=systemd-user-sessions.service network-online.target
Wants=network-online.target
Before=getty@tty1.service serial-getty@ttyS0.service
Conflicts=getty@tty1.service serial-getty@ttyS0.service

[Service]
Type=idle
ExecStart=/usr/libexec/mios/mios-field-install --console
ExecStopPost=-/usr/bin/systemctl --no-block start getty@tty1.service serial-getty@ttyS0.service
StandardOutput=journal+console

[Install]
WantedBy=multi-user.target
UNIT
    ln -sf ../mios-field-install.service "$root/etc/systemd/system/multi-user.target.wants/mios-field-install.service"
}

# The image's layers, top first, as the short links overlay mounts take (store/overlay/l/...).
cmd_layers() { # STORE IMAGE_ID
    local store="$1" top id
    # shellcheck disable=SC2016  # jq variables
    top="$(jq -r --arg id "$2" '.[] | select(.id == $id) | .layer' "$store/overlay-images/images.json")"
    [[ -n "$top" ]] || die "image $2 is not in $store"
    # shellcheck disable=SC2016  # jq variables
    jq -r --arg top "$top" 'map({key: .id, value: (.parent // "")}) | from_entries as $p
        | [$top | recurse(if $p[.] == "" then empty else $p[.] end)] | .[]' "$store/overlay-layers/layers.json" |
    while read -r id; do
        [[ -f "$store/overlay/$id/link" ]] || die "layer $id has no link in $store"
        printf 'l/%s\n' "$(cat "$store/overlay/$id/link")"
    done
}

# mksquashfs pseudo definitions: a directory a rootless store marks opaque with
# user.overlay.opaque gets trusted.overlay.opaque too, which overlayfs and podman read as root.
cmd_opaque() { # STORE
    python3 -I - "$1" <<'PY'
import os, sys
store = sys.argv[1]
base = os.path.join(store, "overlay")
for layer in sorted(os.listdir(base)):
    diff = os.path.join(base, layer, "diff")
    if not os.path.isdir(diff):
        continue
    for d, _, _ in os.walk(diff):   # every directory once; links to directories are not followed
        try:
            if os.getxattr(d, "user.overlay.opaque", follow_symlinks=False) != b"y":
                continue
        except OSError:
            continue
        rel = os.path.relpath(d, store).replace("\\", "\\\\").replace('"', '\\"')
        print(f'"{rel}" x trusted.overlay.opaque=y')
PY
}

# In `podman unshare`: the image into a store of its own, its layer list, then the squashfs.
cmd_store() { # IMAGE WORK
    local image="$1" work="$2" id opts
    id="$(podman image inspect --format '{{.Id}}' "$image")"
    skopeo copy -q "containers-storage:$image" "containers-storage:[overlay@$work/store+$work/run]$image"
    cmd_layers "$work/store" "$id" > "$work/store/mios-layers"
    opts="lowerdir=$(paste -sd: "$work/store/mios-layers"),upperdir=$LIVE/rw/upper,workdir=$LIVE/rw/work"
    (( ${#opts} < 4000 )) || die "$image has $(wc -l < "$work/store/mios-layers") layers, too many for one overlay mount: rechunk it (just rechunk)"
    : > "$work/store/mios-overlay-options"
    cmd_opaque "$work/store" > "$work/opaque.pseudo"
    rm -rf "$work/store/overlay-containers"
    mksquashfs "$work/store" "$work/iso/LiveOS/mios.sqfs" -noappend -quiet -no-progress -xattrs \
        -comp "$(setting field.installer compression)" -Xcompression-level "$(setting field.installer compression_level)" \
        -pf "$work/opaque.pseudo"
}

# Runs in the image (podman run): the kernel, start files with 90mios-live, shim and GRUB.
# shellcheck disable=SC2016  # expands in the image
BOOT_FILES='set -euo pipefail
kv="$(ls /usr/lib/modules | sort -V | tail -n1)"
efi() { { find /usr/lib/bootupd /usr/lib/efi /boot/efi -name "$1" 2>/dev/null || true; } | sort | tail -n1; }
shim="$(efi shimx64.efi)"; grub="$(efi grubx64.efi)"; mm="$(efi mmx64.efi)"
[ -n "$shim" ] && [ -n "$grub" ] || { echo "the image has no shimx64.efi and grubx64.efi" >&2; exit 1; }
cp "$shim" /out/BOOTX64.EFI; cp "$grub" /out/grubx64.efi; [ -z "$mm" ] || cp "$mm" /out/mmx64.efi
cp "/usr/lib/modules/$kv/vmlinuz" /out/vmlinuz
mkdir -p /out/kargs.d; cp /usr/lib/bootc/kargs.d/*.toml /out/kargs.d/ 2>/dev/null || true
dracut --quiet --force --no-hostonly --reproducible --kver "$kv" --add mios-live --omit "$1" /out/initrd.img'

cmd_installer() { # ISO [IMAGE]
    (( $# >= 1 )) || { usage >&2; exit 2; }
    need podman skopeo mksquashfs xorriso mkfs.vfat mmd mcopy jq python3 paste
    local iso="$1" image="${2:-$(installer_image)}" work vol f
    podman image exists "$image" || die "$image is not in this user's podman store: build the image first (just build)"
    work="$CACHE/installer"
    [[ ! -e "$work" ]] || podman unshare rm -rf "$work"   # the store's files belong to sub-IDs
    mkdir -p "$work/iso/LiveOS" "$work/iso/images/pxeboot" "$work/boot"
    log_info "$image: its layers into the ISO's store"
    # Its own mount namespace: the store's driver mounts end with it.
    podman unshare unshare --mount --propagation private bash "$SELF/${0##*/}" _store "$image" "$work"
    log_info "$image: kernel, start files, shim and GRUB"
    podman run --rm --pull=never --network=none --security-opt label=disable --user 0 --entrypoint /bin/bash \
        -v "$ROOT/usr/lib/dracut/modules.d/90mios-live:/usr/lib/dracut/modules.d/90mios-live:ro" \
        -v "$work/boot:/out" "$image" -c "$BOOT_FILES" _ "$(setting field.installer dracut_omit)"
    mv "$work/boot/vmlinuz" "$work/boot/initrd.img" "$work/iso/images/pxeboot/"
    cmd_render "$work/iso" "$work/boot/kargs.d" "$image"
    for f in BOOTX64.EFI grubx64.efi mmx64.efi; do [[ ! -f "$work/boot/$f" ]] || cp "$work/boot/$f" "$work/iso/EFI/BOOT/"; done

    # The EFI system partition the firmware starts from: shim, GRUB and the same menu.
    truncate -s 16M "$work/efiboot.img"
    mkfs.vfat -n EFIBOOT "$work/efiboot.img" >/dev/null
    mmd -i "$work/efiboot.img" ::/EFI ::/EFI/BOOT
    mcopy -i "$work/efiboot.img" "$work/iso/EFI/BOOT/"* ::/EFI/BOOT/
    vol="$(setting field.installer volume_id)"
    mkdir -p "$(dirname "$iso")"; rm -f "$iso.part"
    xorriso -as mkisofs -quiet -o "$iso.part" -V "$vol" -r -J -joliet-long -iso-level 3 \
        -partition_offset 16 -appended_part_as_gpt \
        -append_partition 2 C12A7328-F81F-11D2-BA4B-00A0C93EC93B "$work/efiboot.img" \
        -e --interval:appended_partition_2:all:: -no-emul-boot "$work/iso"
    mv "$iso.part" "$iso"
    podman unshare rm -rf "$work"
    log_ok "$iso: $image live and its installer, $(( $(stat -c %s "$iso") / 1048576 )) MiB"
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
    local target="$1" mios="${2:-$ROOT}" boot="${3:-$(setting bootstrap bootstrap_repo)}" label branch work off part r urls
    label="$(setting field.repo_partition label)"; branch="$(setting image branch)"
    if [[ -d "$target" ]]; then
        [[ "$(findmnt -no LABEL --target "$target")" == "$label" || -f "$target/RELEASE.txt" ]] \
            || die "$target is not the $label volume of a field drive"
    else
        # shellcheck disable=SC2016  # jq variable
        off="$(sfdisk -J "$target" | jq -r --arg l "$label" '.partitiontable.partitions[] | select(.name == $l) | .start')"
        [[ -n "$off" ]] || die "$target has no $label partition"
        part="$target@@$(( off * 512 ))"
    fi

    work="$CACHE/drive"; mkdir -p "$work/repos"
    bare "$mios" "$work/repos/MiOS.git" > "$work/RELEASE.txt"
    bare "$boot" "$work/repos/mios-bootstrap.git" >> "$work/RELEASE.txt"
    git -C "$work/repos/MiOS.git" show "$branch:usr/share/mios/mios.toml" > "$work/mios.toml"
    rm -f "$work/install-mios.sh" "$target/install-mios.sh" 2>/dev/null || true   # the Fedora Server step of older drives
    # With GIT_CONFIG_SYSTEM naming this file and the volume copied to $TARGET_COPY, Git reads
    # the published addresses from the copy instead. They are the addresses the staged sources name.
    printf '[safe]\n\tdirectory = *\n' > "$work/gitconfig"
    for r in MiOS mios-bootstrap; do
        urls="$({ cat "$work/mios.toml"
                  git -C "$work/repos/mios-bootstrap.git" grep -h -i github "$branch" -- mios.toml installation/mios-install.sh || true
                } | grep -oiE "https://github\.com/[a-z0-9-]+/$r\.git" | sort -u)" || die "the sources name no published address of $r"
        printf '[url "file://%s/repos/%s.git"]\n' "$TARGET_COPY" "$r"
        # shellcheck disable=SC2086  # one address per word
        printf '\tinsteadOf = %s\n' $urls
    done >> "$work/gitconfig"

    if [[ -d "$target" ]]; then
        rm -f "$target"/repos/*/objects/pack/pack-*
        cp -rT "$work" "$target"
        sync -f "$target"
    else
        mdel -i "$part" '::/repos/MiOS.git/objects/pack/*' '::/repos/mios-bootstrap.git/objects/pack/*' ::/install-mios.sh 2>/dev/null || true
        mcopy -s -o -i "$part" "$work"/* ::/
    fi
    log_ok "$target now carries the MiOS sources $(head -c 12 "$work/RELEASE.txt")"
}


case "${1:-}" in
    memtest) shift; cmd_memtest "$@" ;;
    toolkit) shift; cmd_toolkit "$@" ;;
    installer) shift; cmd_installer "$@" ;;
    xbox)    shift; cmd_xbox "$@" ;;
    plan)    shift; cmd_plan "$@" ;;
    build)   shift; cmd_build "$@" ;;
    mios)    shift; cmd_mios "$@" ;;
    _fill)   shift; cmd_fill "$@" ;;
    _store)  shift; cmd_store "$@" ;;
    _render) shift; cmd_render "$@" ;;
    _layers) shift; cmd_layers "$@" ;;
    _opaque) shift; cmd_opaque "$@" ;;
    -h|--help) usage ;;
    *) usage >&2; exit 2 ;;
esac
