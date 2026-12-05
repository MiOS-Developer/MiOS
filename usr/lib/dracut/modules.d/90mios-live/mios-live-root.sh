#!/usr/bin/sh
# AI-hint: Mounts the field drive's live MiOS at /sysroot: the ISO by its label, the container store in LiveOS/mios.sqfs, and the image's layers (listed top first in mios-layers) as overlay lower layers under a RAM upper layer. Then copies the ISO's mios-live/root files (installer, its settings) into the live root.
# AI-related: usr/lib/dracut/modules.d/90mios-live/mios-live-generator.sh, installation/field-image.sh, usr/libexec/mios/mios-field-install
# usage: mios-live-root DEVICE   (rd.mios.live.ram=<tmpfs size> sets the RAM for changes, default 50%)
set -eu
dev="$1"
live=/run/mios-live
ram=50%
for arg in $(cat /proc/cmdline); do
    case "$arg" in rd.mios.live.ram=*) ram="${arg#rd.mios.live.ram=}" ;; esac
done

mkdir -p "$live/iso" "$live/store" "$live/rw"
mount -t iso9660 -o ro "$dev" "$live/iso"
mount -t squashfs -o ro,loop "$live/iso/LiveOS/mios.sqfs" "$live/store"
mount -t tmpfs -o "mode=0755,size=$ram" mios-live-rw "$live/rw"
mkdir -p "$live/rw/upper" "$live/rw/work"
# Short layer links (l/XXXX) keep the option string within one page for a hundred layers.
lower="$(tr '\n' ':' < "$live/store/mios-layers" | sed 's/:*$//')"
opts="$(cat "$live/store/mios-overlay-options" 2>/dev/null || true)"
cd "$live/store/overlay"
mount -t overlay mios-live -o "lowerdir=$lower,upperdir=$live/rw/upper,workdir=$live/rw/work${opts:+,$opts}" /sysroot
cd /
[ ! -d "$live/iso/mios-live/root" ] || cp -a "$live/iso/mios-live/root/." /sysroot/
