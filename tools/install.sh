#!/usr/bin/env bash
# MIOS_INSTALLER_ROLE=bootc-baremetal-disk-installer
# AI-hint: Offline bare-metal installer for MiOS: installs the staged oci-archive on MiOS-Repo through mios-install, tracking [image].ref for upgrades.
set -euo pipefail

DRY_RUN=0
TARGET_DISK=""
REPO_DEV="$(blkid -L "MiOS-Repo" 2>/dev/null || true)"
if [[ -n "$REPO_DEV" ]]; then
    mkdir -p /mnt/mios-repo
    mount "$REPO_DEV" /mnt/mios-repo 2>/dev/null || true
fi
# Media staged before [field.data_partition].image_archive existed carry the archive here.
LEGACY_ARCHIVE="/mnt/mios-repo/mios-latest.tar"
OCI_ARCHIVE="${MIOS_OCI_ARCHIVE:-}"

# One [field.data_partition] key from the SSOT the stick carries, then this checkout's,
# then the host's. Prints nothing when none has it; the caller never defaults it.
ssot_field_data() {
    command -v python3 >/dev/null 2>&1 || return 0
    python3 - "$1" /mnt/mios-repo/mios.toml \
        "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/usr/share/mios/mios.toml" \
        /usr/share/mios/mios.toml <<'PY' 2>/dev/null || true
import sys, tomllib
for path in sys.argv[2:]:
    try:
        with open(path, 'rb') as stream:
            value = tomllib.load(stream)['field']['data_partition'][sys.argv[1]]
    except Exception:
        continue
    if isinstance(value, str) and value.strip():
        print(value.strip())
        break
PY
}

# The stager writes the archive into MiOS-Data at [field.data_partition].image_archive.
# MIOS_DATA_MP names an already-mounted MiOS-Data; otherwise its label is mounted.
resolve_archive() {
    local rel label data_dev data_mp="${MIOS_DATA_MP:-}"
    rel="$(ssot_field_data image_archive)"
    rel="${rel#/}"
    if [[ -n "$rel" && "/$rel/" != */../* ]]; then
        if [[ -z "$data_mp" ]]; then
            label="$(ssot_field_data label)"
            data_dev=""
            [[ -n "$label" ]] && data_dev="$(blkid -L "$label" 2>/dev/null || true)"
            if [[ -n "$data_dev" ]]; then
                mkdir -p /mnt/mios-data
                mount -o ro "$data_dev" /mnt/mios-data 2>/dev/null || true
                data_mp=/mnt/mios-data
            fi
        fi
        if [[ -n "$data_mp" && -f "$data_mp/$rel" ]]; then
            printf '%s\n' "$data_mp/$rel"
            return 0
        fi
    else
        echo "[install.sh] [field.data_partition].image_archive is not set; looking only at $LEGACY_ARCHIVE" >&2
    fi
    printf '%s\n' "$LEGACY_ARCHIVE"
}

usage() {
    cat <<EOF
Usage: $0 [options]
Options:
  --target-disk DISK   Target disk (e.g. /dev/sda, /dev/nvme0n1)
  --oci-archive PATH   Path to staged oci-archive (default: MiOS-Data [field.data_partition].image_archive,
                       then $LEGACY_ARCHIVE)
  --dry-run            Print execution plan without making changes
  --help               Show this help message
EOF
    exit 0
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --target-disk) TARGET_DISK="$2"; shift 2 ;;
        --oci-archive) OCI_ARCHIVE="$2"; shift 2 ;;
        --dry-run) DRY_RUN=1; shift ;;
        --help) usage ;;
        *) echo "Unknown option: $1" >&2; exit 1 ;;
    esac
done

[[ -n "$OCI_ARCHIVE" ]] || OCI_ARCHIVE="$(resolve_archive)"

# The installed host tracks [image].ref, not this archive (ADR-0014).
installer="$(command -v mios-install || true)"
if [[ -z "$installer" ]]; then
    echo "[!] mios-install is not installed on this live system" >&2
    exit 1
fi

if [[ -z "$TARGET_DISK" ]]; then
    echo "[install.sh] Available disks:"
    lsblk -d -n -o NAME,SIZE,MODEL 2>/dev/null || true
    echo "[!] Target disk is required. Specify via --target-disk" >&2
    exit 1
fi

args=(disk --target-disk "$TARGET_DISK" --source "oci-archive:$OCI_ARCHIVE")

if (( DRY_RUN )); then
    exec "$installer" "${args[@]}" --dry-run
fi

if [[ "$(id -u)" -ne 0 ]]; then
    echo "[!] Must run as root to perform bare-metal installation" >&2
    exit 1
fi

if [[ ! -f "$OCI_ARCHIVE" ]]; then
    echo "[!] Staged OCI archive not found at $OCI_ARCHIVE" >&2
    exit 1
fi

echo "WARNING: All data on $TARGET_DISK will be destroyed"
read -rp "Type 'YES' to proceed: " CONFIRM
if [[ "$CONFIRM" != "YES" ]]; then
    echo "Installation cancelled"
    exit 0
fi

"$installer" "${args[@]}" --yes
echo "[install.sh] Offline installation complete"
