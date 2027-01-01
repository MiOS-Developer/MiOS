#!/usr/bin/env bash
# AI-hint: Populates the mounted, disposable Field image; never selects a physical disk.
# Populate the mounted, disposable Field image. Never select a physical disk.
set -euo pipefail
src=$1
dest=$2
[[ -d $dest && $dest != / && -s $src/glass/Theme/PATheme.ini ]] || exit 2
mkdir -p "$dest/autorun"
cp -rT "$src/glass" "$dest/autorun/glass"
cp "$src/mios-stage-icons.ps1" "$dest/autorun/"
cp "$src/glass/field.ico" "$dest/autorun/mios.ico"
if [[ ! -e $dest/autorun.inf ]]; then
    printf '%s\r\n' '[autorun]' 'icon=autorun\mios.ico' 'label=MiOS-Field' >"$dest/autorun.inf"
fi
platform="$dest/PortableApps/PortableApps.com"
if [[ -f $platform/PortableAppsPlatform.exe ]]; then
    mkdir -p "$platform/OEM"
    if [[ -e $platform/OEM/Theme ]]; then
        mv -T "$platform/OEM/Theme" "$(mktemp -d "$platform/OEM/Previous.XXXXXXXX")/Theme"
    fi
    cp -rT "$src/glass/Theme" "$platform/OEM/Theme"
    diff -qr "$src/glass/Theme" "$platform/OEM/Theme"
fi
