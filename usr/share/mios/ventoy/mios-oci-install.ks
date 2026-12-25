# AI-hint: Path-B OFFLINE immutable-bootc Anaconda kickstart -- its %post mounts the MiOS-Repo brain partition and finally calls the real tools/install.sh (role bootc-baremetal-disk-installer), which runs `bootc install to-disk --transport oci-archive` from the archive staged on MiOS-Data at [field.data_partition].image_archive, falling back to the legacy /mnt/mios-repo/mios-latest.tar (zero-network). This deploys the REAL immutable ghcr.io/mios-dev/mios image, unlike the sibling mutable-Fedora mios-kickstart.cfg (that stays a separate deploy MODE). No clearpart/%packages here on purpose: the OS is laid down by bootc, not by an Anaconda package transaction.
# AI-related: tools/install.sh, usr/libexec/mios/mios-stage-oci-archive, cat/loopback.cfg, usr/share/mios/ventoy/mios-kickstart.cfg, usr/share/mios/ventoy/ventoy.json, usr/share/mios/mios.toml [field.repo_partition] [field.data_partition], automation/98-drift-checks.sh (checks 81/85/88)

# Non-interactive text install. Booted by cat/loopback.cfg's "Install MiOS from OCI
# archive" entry via `rd.live.image inst.ks=hd:LABEL=MiOS-Repo:/ventoy/mios-oci-install.ks`,
# so this %post runs in the live/installer environment as root; the actual disk
# deployment is performed by tools/install.sh (bootc), not by Anaconda.
text --non-interactive

# Best-effort networking only (--device=link never hangs without a carrier). The
# install itself is zero-network: the immutable image comes from the staged
# oci-archive on the USB, never from a registry pull.
network --bootproto=dhcp --device=link --activate --onboot=on

# Reboot into the freshly bootc-installed MiOS once %post succeeds.
reboot

%post --nochroot --log=/var/log/mios-oci-install.log --erroronfail
set -euo pipefail

# SSOT: mios.toml [field.repo_partition].label. The archive is resolved by
# tools/install.sh: MiOS-Data [field.data_partition].image_archive first, then the
# legacy MiOS-Repo path that media staged before that key still carry.
REPO_LABEL="MiOS-Repo"

echo "[mios-oci-install] Path-B offline immutable install starting..."

# 1. Mount the MiOS-Repo brain partition (read-only) to reach the staged oci-archive
#    tar and the shipped tools/install.sh. install.sh re-resolves + re-mounts the same
#    label itself; a pre-mount here just makes the installer discoverable.
#    One-drive media (installation/mios-common.sh invoke_mios_stage) carry no such
#    partition: MiOS-Repo/ is a DIRECTORY at the root of the Ventoy data volume. Then the
#    first mounted volume, else block device (mounted ro at /mnt/mios-usb), whose
#    $REPO_LABEL/mios.toml exists is used, and MIOS_USB_MP hands that volume to
#    tools/install.sh, which finds MiOS-Repo/ and MiOS-Data/ there the same way.
REPO_MP=/mnt/mios-repo
repo_dev="$(blkid -L "$REPO_LABEL" 2>/dev/null || true)"
if [ -n "$repo_dev" ]; then
    repo_mp="$(findmnt -rn -o TARGET --source "$repo_dev" 2>/dev/null | head -1 || true)"
    if [ -n "$repo_mp" ]; then
        REPO_MP="${repo_mp%/}"
    else
        mkdir -p /mnt/mios-repo
        grep -q " /mnt/mios-repo " /proc/mounts 2>/dev/null || mount -o ro "$repo_dev" /mnt/mios-repo || true
    fi
else
    usb=""
    while read -r _ mp _; do
        mp="$(printf '%b' "$mp")"
        if [ -f "$mp/$REPO_LABEL/mios.toml" ]; then usb="$mp"; break; fi
    done < /proc/mounts
    if [ -z "$usb" ]; then
        for dev in /dev/sd* /dev/nvme* /dev/mmcblk* ; do
            [ -b "$dev" ] || continue
            mkdir -p /mnt/mios-usb
            mount -o ro "$dev" /mnt/mios-usb 2>/dev/null || continue
            if [ -f "/mnt/mios-usb/$REPO_LABEL/mios.toml" ]; then usb=/mnt/mios-usb; break; fi
            umount /mnt/mios-usb 2>/dev/null || true
        done
    fi
    if [ -n "$usb" ]; then
        REPO_MP="${usb%/}/$REPO_LABEL"
        export MIOS_USB_MP="${usb%/}"
        echo "[mios-oci-install] One-drive media: $REPO_MP"
    fi
fi

# 2. Locate the REAL bare-metal installer -- tools/install.sh, uniquely marked
#    MIOS_INSTALLER_ROLE=bootc-baremetal-disk-installer (drift-check 86). Candidate
#    layouts depend on how the USB stager laid out the brain repo (git archive ->
#    repos/, or a named MiOS/ tree). The role-marker grep guards against grabbing the
#    unrelated installation/mios-install.sh guided installer.
installer=""
for cand in \
    "$REPO_MP/repos/tools/install.sh" \
    "$REPO_MP/repos/MiOS/tools/install.sh" \
    "$REPO_MP/repos/mios/tools/install.sh" \
    "$REPO_MP/MiOS/tools/install.sh" \
    "$REPO_MP/mios/tools/install.sh" \
    "$REPO_MP/tools/install.sh" ; do
    if [ -f "$cand" ] && grep -q "MIOS_INSTALLER_ROLE=bootc-baremetal-disk-installer" "$cand"; then
        installer="$cand"
        break
    fi
done
if [ -z "$installer" ]; then
    echo "[mios-oci-install] FATAL: tools/install.sh (bootc-baremetal-disk-installer) not found on $REPO_LABEL." >&2
    exit 1
fi

# 3. The zero-network source of the immutable image: tools/install.sh mounts MiOS-Data
#    and finds [field.data_partition].image_archive there, else the legacy
#    /mnt/mios-repo/mios-latest.tar, and stops by name when neither exists.
#    On <512 GiB sticks (MiOS-Field + MiOS-Repo, no MiOS-Data partition), probe the
#    [field.sysrescue].ar_source_label volume (default MiOS-Field) or scan block devices
#    for <mp>/MiOS-Data/{manifest.json,mios.toml} and export MIOS_USB_MP.
DATA_LABEL="MiOS-Data"
AR_SOURCE_LABEL="MiOS-Field"
ssot_toml=""
for cand in \
    "$REPO_MP/mios.toml" \
    "$(dirname "$(dirname "$installer")")/usr/share/mios/mios.toml" \
    /usr/share/mios/mios.toml; do
    if [ -f "$cand" ]; then
        ssot_toml="$cand"
        break
    fi
done
if [ -n "$ssot_toml" ]; then
    if command -v python3 >/dev/null 2>&1; then
        _labels="$(python3 - "$ssot_toml" <<'PY' 2>/dev/null || true
import sys, tomllib
try:
    field = tomllib.load(open(sys.argv[1], "rb")).get("field") or {}
    dl = (field.get("data_partition") or {}).get("label") or ""
    al = (field.get("sysrescue") or {}).get("ar_source_label") or ""
    print(dl.strip() if isinstance(dl, str) else "")
    print(al.strip() if isinstance(al, str) else "")
except Exception:
    pass
PY
)"
        _dl="$(printf '%s\n' "$_labels" | sed -n '1p')"
        _al="$(printf '%s\n' "$_labels" | sed -n '2p')"
    else
        _dl="$(awk '/^\[field\.data_partition\]/{f=1;next} /^\[/{f=0} f && /^[[:space:]]*label[[:space:]]*=/{if (match($0, /"[^"]*"/)) {print substr($0, RSTART+1, RLENGTH-2); exit}}' "$ssot_toml" 2>/dev/null || true)"
        _al="$(awk '/^\[field\.sysrescue\]/{f=1;next} /^\[/{f=0} f && /^[[:space:]]*ar_source_label[[:space:]]*=/{if (match($0, /"[^"]*"/)) {print substr($0, RSTART+1, RLENGTH-2); exit}}' "$ssot_toml" 2>/dev/null || true)"
    fi
    [ -n "${_dl:-}" ] && DATA_LABEL="$_dl"
    [ -n "${_al:-}" ] && AR_SOURCE_LABEL="$_al"
fi

if [ -z "${MIOS_USB_MP:-}" ] && [ -z "${MIOS_DATA_MP:-}" ]; then
    data_dev="$(blkid -L "$DATA_LABEL" 2>/dev/null || true)"
    if [ -z "$data_dev" ]; then
        usb_data=""
        while read -r _ mp _; do
            mp="$(printf '%b' "$mp")"
            if [ -f "$mp/$DATA_LABEL/manifest.json" ] || [ -f "$mp/$DATA_LABEL/mios.toml" ]; then
                usb_data="$mp"
                break
            fi
        done < /proc/mounts
        if [ -z "$usb_data" ]; then
            ar_dev="$(blkid -L "$AR_SOURCE_LABEL" 2>/dev/null || true)"
            if [ -n "$ar_dev" ]; then
                ar_mp="$(findmnt -rn -o TARGET --source "$ar_dev" 2>/dev/null | head -1 || true)"
                if [ -n "$ar_mp" ] && { [ -f "$ar_mp/$DATA_LABEL/manifest.json" ] || [ -f "$ar_mp/$DATA_LABEL/mios.toml" ]; }; then
                    usb_data="$ar_mp"
                else
                    mkdir -p /mnt/mios-usb
                    if mount -o ro "$ar_dev" /mnt/mios-usb 2>/dev/null; then
                        if [ -f "/mnt/mios-usb/$DATA_LABEL/manifest.json" ] || [ -f "/mnt/mios-usb/$DATA_LABEL/mios.toml" ]; then
                            usb_data=/mnt/mios-usb
                        else
                            umount /mnt/mios-usb 2>/dev/null || true
                        fi
                    fi
                fi
            fi
        fi
        if [ -z "$usb_data" ]; then
            for dev in /dev/sd* /dev/nvme* /dev/mmcblk* ; do
                [ -b "$dev" ] || continue
                mkdir -p /mnt/mios-usb
                mount -o ro "$dev" /mnt/mios-usb 2>/dev/null || continue
                if [ -f "/mnt/mios-usb/$DATA_LABEL/manifest.json" ] || [ -f "/mnt/mios-usb/$DATA_LABEL/mios.toml" ]; then
                    usb_data=/mnt/mios-usb
                    break
                fi
                umount /mnt/mios-usb 2>/dev/null || true
            done
        fi
        if [ -n "$usb_data" ]; then
            export MIOS_USB_MP="${usb_data%/}"
            echo "[mios-oci-install] Data volume ($DATA_LABEL) via $MIOS_USB_MP"
        fi
    fi
fi

# 4. Auto-select the first FIXED (non-removable, RM=0) disk as the install target;
#    the boot USB is removable (RM=1) and loop devices are TYPE=loop, so both are
#    skipped. Operators can override by editing this menu entry's target.
target="$(lsblk -dnro NAME,TYPE,RM | awk '$2=="disk" && $3==0 {print "/dev/"$1; exit}')"
if [ -z "$target" ]; then
    echo "[mios-oci-install] FATAL: no fixed target disk found." >&2
    exit 1
fi

echo "[mios-oci-install] installer=$installer target=$target"

# 5. Hand off to the genuine offline installer. tools/install.sh runs:
#      bootc install to-disk --target-no-signature-verification \
#        --source-imgref "oci-archive:<resolved archive>" "$target"
#    i.e. the immutable --transport oci-archive path, fully offline. Its interactive
#    'Type YES to proceed' confirm gate is satisfied by the piped 'YES'.
echo "YES" | bash "$installer" --target-disk "$target"

echo "[mios-oci-install] Immutable bootc install complete; rebooting into MiOS."
%end
