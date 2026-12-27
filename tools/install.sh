#!/usr/bin/env bash
# MIOS_INSTALLER_ROLE=bootc-baremetal-disk-installer
# AI-hint: Offline bare-metal installer for MiOS: installs the staged oci-archive on MiOS-Repo through mios-install, tracking [image].ref for upgrades.
set -euo pipefail

DRY_RUN=0
TARGET_DISK=""

# Two layouts carry MiOS-Repo and MiOS-Data. installation/stage-mios-repo.sh makes them
# labelled PARTITIONS; installation/mios-common.sh invoke_mios_stage writes them as
# DIRECTORIES named by the label at the root of one drive (the Ventoy data volume).
# A labelled partition wins; else the first mounted volume whose <name>/ holds mios.toml or
# manifest.json. MIOS_USB_MP names that volume and is then the only one looked at.
ONE_DRIVE_ROOT=""
find_on_volume() {
    local name="$1" root marker
    local -a roots=()
    case "$name" in ""|*/*|.|..) return 0 ;; esac
    if [[ -n "${MIOS_USB_MP:-}" ]]; then
        roots=("$MIOS_USB_MP")
    else
        [[ -n "$ONE_DRIVE_ROOT" ]] && roots+=("$ONE_DRIVE_ROOT")
        roots+=(/mnt/usb /run/install/repo /run/install/isodir)
        while IFS= read -r root; do
            roots+=("$(printf '%b' "$root")")
        done < <(findmnt -rn -o TARGET 2>/dev/null || true)
    fi
    for root in "${roots[@]}"; do
        for marker in mios.toml manifest.json; do
            if [[ -f "${root%/}/$name/$marker" ]]; then
                printf '%s\n' "${root%/}/$name"
                return 0
            fi
        done
    done
}

REPO_LABEL="${MIOS_FIELD_REPO_PARTITION_LABEL:-MiOS-Repo}"
REPO_MP="/mnt/mios-repo"
REPO_PRESENT=0
REPO_DEV="$(blkid -L "$REPO_LABEL" 2>/dev/null || true)"
if [[ -n "$REPO_DEV" ]]; then
    _repo_mp="$(findmnt -rn -o TARGET --source "$REPO_DEV" 2>/dev/null | head -1 || true)"
    if [[ -n "$_repo_mp" ]]; then
        REPO_MP="${_repo_mp%/}"
        REPO_PRESENT=1
    else
        mkdir -p /mnt/mios-repo
        if mount "$REPO_DEV" /mnt/mios-repo 2>/dev/null; then
            REPO_PRESENT=1
        fi
    fi
else
    found="$(find_on_volume "$REPO_LABEL")"
    if [[ -n "$found" ]]; then
        REPO_MP="$found"
        ONE_DRIVE_ROOT="$(dirname "$found")"
        REPO_PRESENT=1
    fi
fi
if [[ "$REPO_PRESENT" -eq 0 ]]; then
    # task_3230: degrade open when the MiOS-Repo shadow-config partition is absent.
    echo "[install] ${REPO_LABEL} shadow-config partition not present; degrading open to checkout/host SSOT" >&2
fi
# Media staged before [field.data_partition].image_archive existed carry the archive here.
LEGACY_ARCHIVE="$REPO_MP/mios-latest.tar"
OCI_ARCHIVE="${MIOS_OCI_ARCHIVE:-}"

# One [field.data_partition] key from the SSOT the stick carries, then this checkout's,
# then the host's. Prints nothing when none has it; the caller never defaults it.
ssot_field_data() {
    command -v python3 >/dev/null 2>&1 || return 0
    python3 - "$1" "$REPO_MP/mios.toml" \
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

# One [field.sysrescue] key from the SSOT the stick carries, then this checkout's,
# then the host's. Prints nothing when none has it.
ssot_field_sysrescue() {
    command -v python3 >/dev/null 2>&1 || return 0
    python3 - "$1" "$REPO_MP/mios.toml" \
        "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/usr/share/mios/mios.toml" \
        /usr/share/mios/mios.toml <<'PY' 2>/dev/null || true
import sys, tomllib
for path in sys.argv[2:]:
    try:
        with open(path, 'rb') as stream:
            value = tomllib.load(stream)['field']['sysrescue'][sys.argv[1]]
    except Exception:
        continue
    if isinstance(value, str) and value.strip():
        print(value.strip())
        break
PY
}

# The stager writes the archive into MiOS-Data at [field.data_partition].image_archive.
# MIOS_DATA_MP names an already-mounted MiOS-Data; otherwise its label is mounted, else
# the <label>/ directory on a one-drive volume is used (including probing [field.sysrescue].ar_source_label).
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
                _data_mp="$(findmnt -rn -o TARGET --source "$data_dev" 2>/dev/null | head -1 || true)"
                if [[ -n "$_data_mp" ]]; then
                    data_mp="${_data_mp%/}"
                else
                    mkdir -p /mnt/mios-data
                    mount -o ro "$data_dev" /mnt/mios-data 2>/dev/null || true
                    data_mp=/mnt/mios-data
                fi
            elif [[ -n "$label" ]]; then
                data_mp="$(find_on_volume "$label")"
                if [[ -z "$data_mp" && -z "${MIOS_USB_MP:-}" ]]; then
                    local ar_label ar_dev="" ar_mp=""
                    ar_label="$(ssot_field_sysrescue ar_source_label)"
                    [[ -n "$ar_label" ]] && ar_dev="$(blkid -L "$ar_label" 2>/dev/null || true)"
                    if [[ -n "$ar_dev" ]]; then
                        ar_mp="$(findmnt -rn -o TARGET --source "$ar_dev" 2>/dev/null | head -1 || true)"
                        if [[ -z "$ar_mp" ]]; then
                            ar_mp="/mnt/mios-usb"
                            mkdir -p "$ar_mp"
                            if ! mount -o ro "$ar_dev" "$ar_mp" 2>/dev/null; then
                                ar_mp=""
                            fi
                        fi
                        if [[ -n "$ar_mp" ]]; then
                            MIOS_USB_MP="${ar_mp%/}"
                            export MIOS_USB_MP
                            data_mp="$(find_on_volume "$label")"
                        fi
                    fi
                fi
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

# Keep the public installer CLI unchanged. Its native disk planner accepts
# a kernel device name, so pin the operator's persistent link around the prompt.
[[ -t 0 && -t 2 ]] || { echo "Interactive disk confirmation required" >&2; exit 1; }
[[ "$TARGET_DISK" =~ ^/dev/disk/by-id/[^/]+$ && -L "$TARGET_DISK" ]] ||
    { echo "Use an explicit whole disk under /dev/disk/by-id/" >&2; exit 1; }

disk_identity() {
    local dev sequence plan inventory archive_dev repo_dev
    dev="$(readlink -e -- "$TARGET_DISK")" || return 1
    [[ -b "$dev" ]] || return 1
    sequence="$(cat "/sys/class/block/${dev##*/}/diskseq")" || return 1
    [[ "$sequence" =~ ^[1-9][0-9]*$ ]] || return 1
    plan="$("$installer" disk --target-disk "$dev" --source "oci-archive:$OCI_ARCHIVE" --dry-run --json)" || return 1
    inventory="$(lsblk -bJ --tree -o PATH,TYPE,RM,RO,SIZE,SERIAL,WWN,MAJ:MIN,MOUNTPOINTS,LABEL,PARTLABEL)" || return 1
    archive_dev="$(findmnt -nro MAJ:MIN --target "$OCI_ARCHIVE")" || return 1
    repo_dev="$(findmnt -nro MAJ:MIN --target "${BASH_SOURCE[0]}")" || return 1
    python3 -I - "$dev" "$sequence" "$plan" "$inventory" "$archive_dev" "$repo_dev" <<'PY'
import json, sys
dev, seq, plan, inventory, archive, repo = sys.argv[1:]
p = json.loads(plan)
t = p["target"]
rows = json.loads(inventory)["blockdevices"]
def require(ok):
    if not ok:
        sys.exit("Unsafe, ambiguous or unavailable installer target")
require(archive and repo and seq.isdigit() and int(seq) > 0)
matches = [r for r in rows if r["path"] == dev and r["type"] == "disk"]
require(len(matches) == 1)
disk = matches[0]
require(p["status"] == "success" and p["dry_run"] is True and p["executed"] is False)
require(t["device_path"] == dev and t["status"] == "eligible" and
        t["is_current_boot"] is False and t["is_removable"] is False)
require(disk["rm"] is False and disk["size"] == t["size_bytes"] > 0)
require(isinstance(t["serial"], str) and t["serial"].strip() and t["serial"].isprintable())
identities = [key for key in ("serial", "wwn") if (disk[key] or "").strip()]
require(identities)
for key in identities:
    require(sum(r["type"] == "disk" and r[key] == disk[key] for r in rows) == 1)
for part in [disk, *disk.get("children", [])]:
    require(part["maj:min"] not in (archive, repo))
    require(part is disk or (part["type"] == "part" and not part.get("children")))
    require(part["ro"] is False and isinstance(part["mountpoints"], list) and not any(part["mountpoints"]))
    for key in ("label", "partlabel"):
        require((part[key] or "").casefold() not in {"mios-repo", "mios-data", "mios-field", "ventoy", "vtoyefi"})
print(json.dumps([dev, seq, disk["maj:min"], t["model"], t["serial"], disk["serial"], disk["wwn"], disk["size"]]))
PY
}

approved="$(disk_identity)" || exit 1
printf 'WARNING: All data on %s will be destroyed.\nDisk, sequence, device, model, native ID, serial, WWN and bytes: %s\n' "$TARGET_DISK" "$approved" >&2
IFS= read -rp "Type 'YES' to proceed: " CONFIRM
[[ "$CONFIRM" == YES ]] || { echo "Installation cancelled" >&2; exit 1; }
current="$(disk_identity)" || exit 1
[[ "$current" == "$approved" ]] || { echo "Target changed after confirmation" >&2; exit 1; }
args[2]="$(python3 -I -c 'import json,sys; print(json.loads(sys.argv[1])[0])' "$approved")"
"$installer" "${args[@]}" --yes
echo "[install.sh] Offline installation complete"
