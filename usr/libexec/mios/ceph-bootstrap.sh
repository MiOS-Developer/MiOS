#!/usr/bin/env bash
# AI-hint: Starts CephFS on this machine from [storage.cephfs]: one small monitor, manager, storage daemon and metadata server. `check` changes nothing; a second run continues where the first stopped.
# AI-doc: usr/share/doc/mios/manual/mios.md
set -euo pipefail

TOML_GET="${MIOS_TOML_GET:-/usr/libexec/mios/mios-toml-get}"
CEPH_ETC="${MIOS_CEPH_ETC:-/etc/ceph}"
CEPH_VAR="${MIOS_CEPH_VAR:-/var/lib/ceph}"
UNITS="${MIOS_UNIT_DIR:-/etc/systemd/system}"
CONF="$CEPH_ETC/ceph.conf"
ADMIN_KEY="$CEPH_ETC/ceph.client.admin.keyring"
SHARED_CLIENT=client.mios-shared   # mounts /services only; mios-shared-data uses it
SHARED_KEY="$CEPH_ETC/ceph.$SHARED_CLIENT.keyring"
# Its presence turns on the CephFS check at login in system-auth (pam_listfile); it lists accounts the check skips.
PAM_GATE="${MIOS_CEPH_PAM_GATE:-/etc/mios/pam/cephfs-skip-users}"

log() { printf '[ceph-bootstrap] %s\n' "$*" >&2; }
die() { log "ERROR: $*"; exit 1; }
cfg() { "$TOML_GET" storage.cephfs "$1" "${2:-}"; }

# ---- Decisions. Each prints its answer, or says why not and fails. They change nothing.

# The [storage.cephfs].monitors entry this machine holds, as address/prefix. Never guessed from the
# default route: every client stores this address, and changing it later stops the storage.
mon_address() {
    ip -j -4 addr show up | jq -er --argjson want "$(cfg monitors '[]')" '
        [.[] | select(.ifname != "lo") | .addr_info[] | select(.scope == "global")] as $have
        | first($want[] | sub(":[0-9]+$"; "") as $w | $have[] | select(.local == $w) | "\(.local)/\(.prefixlen)")' && return 0
    log "set [storage.cephfs].monitors to an address of this machine that the other machines reach"
    return 1
}

osd_device_state() { # <device> <volume group/volume> <GiB>
    local device="$1" vol="$2" size="$3" pv vg mounted signatures bytes rows
    [[ -n "$device" ]] || { volume_state "$vol" "$size"; return; }
    [[ "$device" =~ ^/dev/[A-Za-z0-9_.-]+$ && -b "$device" ]] || die "configured OSD device is not a block device: $device"
    [[ "$(lsblk -dnro TYPE -- "$device")" == disk ]] || die "$device is not a whole disk"
    rows="$(lsblk -nr -o NAME -- "$device" | wc -l)"
    [[ "$rows" -eq 1 ]] || die "$device has child partitions; refusing to use it for Ceph"
    mounted="$(findmnt -rn -S "$device" || :)"
    [[ -z "$mounted" ]] || die "$device is mounted; refusing to use it for Ceph"
    vg="${vol%%/*}"
    pv="$(pvs --noheadings -o pv_name -- "$device" 2>/dev/null | tr -d '[:space:]' || :)"
    if [[ -n "$pv" ]]; then
        [[ "$pv" == "$device" ]] || die "LVM reports an unexpected PV for $device"
        vg_actual="$(pvs --noheadings -o vg_name -- "$device" 2>/dev/null | tr -d '[:space:]' || :)"
        if [[ -n "$vg_actual" && "$vg_actual" != "$vg" ]]; then
            die "$device already belongs to volume group $vg_actual, not $vg"
        fi
        [[ -n "$vg_actual" ]] || { echo create-vg; return 0; }
        volume_state "$vol" "$size"
        return
    fi
    signatures="$(wipefs --noheadings -- "$device" 2>/dev/null)" || die "cannot inspect $device signatures"
    [[ -z "$signatures" ]] || die "$device has existing signatures; refusing to erase data"
    bytes="$(blockdev --getsize64 "$device")" || die "cannot read $device size"
    (( bytes >= size * 1073741824 )) || die "$device is smaller than the configured $size GiB OSD"
    echo init
}

prepare_osd_device() {
    local device="$1" vol="$2" vg state
    [[ -n "$device" ]] || return 0
    vg="${vol%%/*}"
    state="$(osd_device_state "$device" "$vol" "$(cfg osd_size_gib)")"
    [[ "$state" == init || "$state" == create-vg ]] || return 0
    if [[ "$state" == init ]]; then pvcreate --yes -- "$device"; fi
    if vgs "$vg" >/dev/null 2>&1; then
        vgextend "$vg" "$device"
    else
        vgcreate "$vg" "$device"
    fi
}

# create | prepare | ready. Ceph only gets a volume this script created, so a disk, a partition or
# a volume that may hold data can never be chosen.
volume_state() { # <volume group>/<volume> <GiB>
    local vol="$1" size="$2" tags free old
    if [[ ! "$vol" =~ ^[A-Za-z0-9_][A-Za-z0-9_.+-]*/[A-Za-z0-9_][A-Za-z0-9_.+-]*$ ]]; then
        log "[storage.cephfs].osd_volume must be <volume group>/<volume>, never a disk or partition: '$vol'"
        return 1
    fi
    if tags="$(lvs --noheadings -o lv_tags "$vol" 2>/dev/null)"; then
        tags=",${tags//[[:space:]]/},"
        if [[ "$tags" != *,mios-osd,* ]]; then
            log "$vol already exists and was not created for Ceph: it may hold data"
            return 1
        fi
        [[ "$tags" == *,mios-osd-ready,* ]] && { echo ready; return 0; }
        if [[ "$tags" == *,ceph.osd_id=* ]]; then
            log "$vol was not finished and never held data: run 'lvremove $vol', then this again"
            return 1
        fi
        if ! old="$(wipefs --noheadings "/dev/$vol")" || [[ -n "$old" ]]; then
            log "$vol holds data Ceph did not write, or cannot be read"
            return 1
        fi
        echo prepare
        return 0
    fi
    free="$(vgs --noheadings --units b --nosuffix -o vg_free "${vol%%/*}" 2>/dev/null | tr -d '[:space:]')" || free=
    if [[ ! "$free" =~ ^[0-9]+$ ]] || (( free < size * 1073741824 )); then
        log "volume group '${vol%%/*}' does not have $size GiB unassigned"
        return 1
    fi
    echo create
}

# The daemons must fit in memory_limit_gib together, and the machine must have that plus 1 GiB free.
memory_fits() {
    local osd mon mds limit free
    osd="$(cfg osd_memory_target_mib)"; mon="$(cfg mon_memory_target_mib)"
    mds="$(cfg mds_cache_memory_limit_gib)"; limit="$(cfg memory_limit_gib)"
    if (( osd < 896 )); then
        log "osd_memory_target_mib is $osd; Ceph accepts 896 or more"
        return 1
    fi
    if (( osd + mon + mds * 1024 + 512 > limit * 1024 )); then   # 512: the manager has no setting of its own
        log "the Ceph daemons need more than memory_limit_gib = $limit"
        return 1
    fi
    free="$(awk '/^MemAvailable:/ {print int($2 / 1024)}' "${MIOS_MEMINFO:-/proc/meminfo}")"
    if (( free < (limit + 1) * 1024 )); then
        log "free $(( (limit + 1) * 1024 - free )) MiB of memory first: Ceph needs $limit GiB and 1 GiB must stay free"
        return 1
    fi
}

# A copy on the same machine protects nothing, so there are never more copies than machines.
copies_fit() { # <copies> <machines that store data>
    if [[ ! "$1" =~ ^[123]$ ]] || (( $1 > $2 )); then
        log "copies = $1 needs $1 machines that store data; there are $2"
        return 1
    fi
}

# The firewall rules for Ceph: one per machine in [storage.cephfs].peers, and none for a network.
peer_rules() { # reads addresses, one per line
    local a s
    while read -r a; do
        [[ -n "$a" ]] || continue
        if [[ ! "$a" =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ || "$a" == 0.0.0.0 ]]; then
            log "[storage.cephfs].peers takes single IPv4 addresses, not '$a'"
            return 1
        fi
        for s in ceph ceph-mon; do
            printf 'rule family="ipv4" source address="%s" service name="%s" accept\n' "$a" "$s"
        done
    done
}

ceph_image() {
    local image tag
    image="$("$TOML_GET" image.sidecars ceph)"; tag="$("$TOML_GET" versions ceph)"
    if [[ ! "$tag" =~ ^v[0-9] ]]; then
        log "[versions].ceph must name a release such as v21: the registry has no '$tag'"
        return 1
    fi
    echo "${image%:*}:$tag"
}

# A second cluster beside an older one would leave the older one's data unreadable.
first_cluster() { # <state of the data volume>
    local old
    if [[ "$1" == ready ]]; then
        log "$(cfg osd_volume) holds CephFS data, but the keys in $CEPH_ETC are missing: restore $CEPH_ETC and $CEPH_VAR from a backup. Do not remove the volume"
        return 1
    fi
    old="$(find "$CEPH_VAR" -mindepth 1 -maxdepth 1 -type d -name '????????-????-????-????-????????????' -printf '%f ' 2>/dev/null || :)"
    if [[ -n "$old" ]]; then
        log "$CEPH_VAR has a cluster without keys: $old. If CephFS never ran here, remove it: cephadm rm-cluster --force --fsid $old"
        return 1
    fi
}

cluster_exists() { [[ -s "$ADMIN_KEY" ]] && grep -q '^[[:space:]]*fsid' "$CONF" 2>/dev/null; }

# ---- Steps. Each one is skipped when it is already done.

settings() { # <address/prefix>
    local copies
    copies="$(cfg copies 1)"
    cat <<EOF
[global]
public_network = $1
osd_pool_default_size = $copies
[mon]
mon_allow_pool_size_one = true
mon_memory_target = $(( $(cfg mon_memory_target_mib) * 1048576 ))
mon_data_avail_warn = 15
[osd]
osd_memory_target_autotune = false
osd_memory_target = $(( $(cfg osd_memory_target_mib) * 1048576 ))
[mds]
mds_cache_memory_limit = $(( $(cfg mds_cache_memory_limit_gib) * 1073741824 ))
EOF
}

create_cluster() {
    local addr dir
    addr="$(mon_address)"
    # A file without an fsid holds client settings only, and would make cephadm stop.
    [[ ! -e "$CONF" ]] || mv "$CONF" "$CONF.before-bootstrap"
    dir="$(mktemp -d)"
    settings "$addr" > "$dir/settings.conf"
    # --image: the packaged default is a development build. --skip-ssh: MiOS does not allow root
    # logins, so every daemon is started here. --skip-firewalld: cephadm would open Ceph to everyone.
    cephadm --image "$IMAGE" bootstrap --mon-ip "${addr%/*}" --config "$dir/settings.conf" \
        --skip-ssh --skip-firewalld --skip-mon-network --skip-prepare-host --skip-dashboard \
        --skip-monitoring-stack --allow-fqdn-hostname \
        --output-config "$CONF" --output-keyring "$ADMIN_KEY" || { rm -rf "$dir"; die "cephadm bootstrap failed"; }
    rm -rf "$dir"
    chmod 0600 "$ADMIN_KEY"
}

limits() { # one memory limit for all daemons, and how they start with the machine
    local addr slice
    addr="$(mon_address)"
    install -d -m 0755 "$UNITS/ceph-$FSID@.service.d"
    # They start once the monitor's address exists, and never give up: by default systemd stops trying after
    # five failures, and the services on CephFS would stay off. At shutdown the address goes last.
    cat > "$UNITS/ceph-$FSID@.service.d/10-mios.conf" <<EOF
[Unit]
After=tailscaled.service
RequiresMountsFor=$CEPH_VAR
StartLimitIntervalSec=0
[Service]
OOMScoreAdjust=-900
ExecStartPre=/usr/bin/bash -c 'until ip -4 -o addr | grep -qF " ${addr%/*}/"; do sleep 2; done'
EOF
    systemctl daemon-reload
    slice="$(systemctl show -p Slice --value "ceph-$FSID@mon.$(hostname -s).service")"
    systemctl set-property "$slice" "MemoryMax=$(cfg memory_limit_gib)G"
}

wait_for() { # <what> <command...>
    local what="$1" end=$(( SECONDS + ${MIOS_CEPH_WAIT_S:-300} )); shift
    until "$@" >/dev/null 2>&1; do
        (( SECONDS < end )) || die "$what did not start within 5 minutes; see: journalctl -u 'ceph-*'"
        sleep 5
    done
}

# The configuration and one daemon's key, on a pipe: never in a file, an argument or the log.
credentials() { jq -n --rawfile config "$CONF" --rawfile keyring <(ceph auth get "$1" 2>/dev/null) '{config: $config, keyring: $keyring}'; }
deploy() { # <daemon> [options]
    credentials "$1" | cephadm --image "$IMAGE" deploy --fsid "$FSID" --name "$1" --skip-firewalld --config-json - "${@:2}"
}

# The dashboard module is off. Turned on, it listens where the launcher, the firewall and the Portal expect it.
dashboard_port() {
    ceph config set mgr mgr/dashboard/ssl_server_port \
        "${MIOS_PORTS_CEPH_DASHBOARD:-$("$TOML_GET" ports ceph_dashboard)}" || log "the dashboard keeps Ceph's own port"
}

add_osd() {
    local vol size state uuid id osds crypt=()
    vol="$(cfg osd_volume)"; size="$(cfg osd_size_gib)"
    state="$(volume_state "$vol" "$size")"
    if [[ "$state" == create ]]; then
        lvcreate --yes --wipesignatures y --addtag mios-osd --size "${size}g" --name "${vol#*/}" "${vol%%/*}"
        state=prepare
    fi
    if [[ "$state" == prepare ]]; then
        [[ "$("$TOML_GET" blade.storage at_rest dmcrypt)" != dmcrypt ]] || crypt=(--dmcrypt)
        credentials client.bootstrap-osd |
            cephadm --image "$IMAGE" ceph-volume --fsid "$FSID" --config-json - -- lvm prepare --data "$vol" "${crypt[@]}"
        lvchange --quiet --addtag mios-osd-ready "$vol"
    fi
    uuid="$(lvs --noheadings -o lv_tags "$vol" | tr ', ' '\n' | sed -n 's/^ceph\.osd_fsid=//p')"
    osds="$(ceph osd dump -f json)" || die "the monitor does not answer"
    id="$(jq -er --arg u "$uuid" '.osds[] | select(.uuid == $u) | .osd' <<<"$osds")" ||
        die "$vol belongs to another Ceph cluster and may hold its data"
    # The only other copy of the disk key is in the monitor's records. Without it the data cannot be read.
    if [[ ! -s "$CEPH_ETC/osd-$uuid.luks" && "$(lvs --noheadings -o lv_tags "$vol")" == *ceph.encrypted=1* ]]; then
        (umask 077; ceph config-key get "dm-crypt/osd/$uuid/luks" > "$CEPH_ETC/osd-$uuid.luks.new")
        mv "$CEPH_ETC/osd-$uuid.luks.new" "$CEPH_ETC/osd-$uuid.luks"
    fi
    systemctl is-active --quiet "ceph-$FSID@osd.$id.service" || deploy "osd.$id" --osd-fsid "$uuid"
    wait_for "the storage daemon" ceph_has osd dump ".osds | any(.osd == $id and .up == 1)"
}

ceph_has() { timeout 20 ceph "$1" "$2" -f json 2>/dev/null | jq -e "$3" >/dev/null; } # <command> <subcommand> <test>

set_copies() {
    local copies machines pool
    copies="$(cfg copies 1)"
    machines="$(ceph osd tree -f json | jq '[.nodes[] | select(.type == "host" and (.children | length) > 0)] | length')"
    copies_fit "$copies" "$machines"
    ceph config set global osd_pool_default_size "$copies"
    for pool in $(ceph osd pool ls); do
        ceph osd pool set "$pool" size "$copies" --yes-i-really-mean-it
        ceph osd pool set "$pool" min_size "$(( copies - copies / 2 ))"
    done
}

add_filesystem() {
    local fs meta hot bulk pool mds dir
    fs="$(cfg fs_name cephfs)"; meta="$(cfg metadata_pool)"; hot="$(cfg data_pool_hot)"; bulk="$(cfg data_pool_bulk)"
    for pool in "$meta" "$hot" "$bulk"; do
        ceph osd pool ls | grep -qxF "$pool" || ceph osd pool create "$pool"
    done
    ceph_has fs ls "any(.name == \"$fs\")" || ceph fs new "$fs" "$meta" "$hot"
    ceph_has fs ls "any(.name == \"$fs\" and (.data_pools | index(\"$bulk\")))" || ceph fs add_data_pool "$fs" "$bulk"
    mds="mds.$fs.$(hostname -s)"
    ceph auth get-or-create "$mds" mon 'profile mds' osd 'allow rw tag cephfs *=*' mds allow >/dev/null
    systemctl is-active --quiet "ceph-$FSID@$mds.service" || deploy "$mds"
    wait_for "CephFS" ceph_has fs status '.mdsmap | any(.state == "active")'
    if [[ ! -s "$SHARED_KEY" ]]; then
        dir="$(mktemp -d)"
        mount -t ceph "admin@.$fs=/" "$dir"
        mkdir -p "$dir/services"
        umount "$dir"; rmdir "$dir"
        (umask 077; ceph fs authorize "$fs" "$SHARED_CLIENT" /services rw > "$SHARED_KEY.new")
        mv "$SHARED_KEY.new" "$SHARED_KEY"
    fi
}

firewall() { # opens Ceph to the machines in peers and closes it to every other address
    local zone dev addr want rule
    addr="$(mon_address)"
    dev="$(ip -j -4 addr show up | jq -r --arg a "${addr%/*}" '.[] | select(.addr_info[].local == $a) | .ifname')"
    zone="$(firewall-cmd --get-zone-of-interface="$dev" 2>/dev/null)" || zone="$(firewall-cmd --get-default-zone)"
    want="$(cfg peers '[]' | jq -r '.[]' | peer_rules)"
    while read -r rule; do
        if [[ "$rule" != *'service name="ceph'* ]] || grep -qxF "$rule" <<<"$want"; then continue; fi
        firewall-cmd --quiet --zone="$zone" --remove-rich-rule="$rule" || :
        firewall-cmd --quiet --permanent --zone="$zone" --remove-rich-rule="$rule"
    done < <(firewall-cmd --permanent --zone="$zone" --list-rich-rules)
    while read -r rule; do
        [[ -n "$rule" ]] || continue
        firewall-cmd --quiet --zone="$zone" --add-rich-rule="$rule"
        firewall-cmd --quiet --permanent --zone="$zone" --add-rich-rule="$rule"
    done <<<"$want"
}

check() {
    local tool failed=0 state
    for tool in cephadm ceph podman lvcreate jq; do
        command -v "$tool" >/dev/null || { log "$tool is not installed"; failed=1; }
    done
    (( failed == 0 )) || return 1
    IMAGE="$(ceph_image)" && log "image: $IMAGE" || failed=1
    local device vol
    device="$(cfg osd_device)"; vol="$(cfg osd_volume)"
    if [[ -n "$device" ]]; then
        for tool in lsblk findmnt pvs vgs pvcreate vgcreate vgextend wipefs blockdev; do
            command -v "$tool" >/dev/null || { log "$tool is not installed"; failed=1; }
        done
    fi
    state="$(osd_device_state "$device" "$vol" "$(cfg osd_size_gib)")" && log "data volume: $state $vol${device:+ on $device}" || failed=1
    if cluster_exists; then
        log "cluster: exists"
    else
        first_cluster "$state" || failed=1
        mon_address >/dev/null && log "address: $(mon_address)" || failed=1
        memory_fits && log "memory: enough" || failed=1
        copies_fit "$(cfg copies 1)" 1 || failed=1
    fi
    return "$failed"
}

# system-auth runs the CephFS login check only where this file exists; CephFS being on here is what creates it.
login_check_on() { [[ -e "$PAM_GATE" ]] || install -D -m 0644 /dev/null "$PAM_GATE"; }

main() {
    if [[ "$(cfg enable false)" != true ]]; then
        log "disabled by [storage.cephfs].enable"
        return 0
    fi
    if [[ -z "$(cfg osd_volume)" ]]; then
        die "[storage.cephfs].osd_volume is empty while CephFS is enabled"
    fi
    case "${1:-run}" in
        check) check ;;
        copies) set_copies ;;
        firewall) firewall ;;
        run)
            check || die "nothing was changed"
            login_check_on
            cluster_exists || create_cluster
            prepare_osd_device "$(cfg osd_device)" "$(cfg osd_volume)"
            FSID="$(sed -n 's/^[[:space:]]*fsid[[:space:]]*=[[:space:]]*//p' "$CONF")"
            limits
            wait_for "the monitor" timeout 20 ceph mon stat
            # Nothing here can log in to a machine, so the manager's own deployment module stays off.
            ceph orch set backend '' 2>/dev/null || :
            ceph mgr module disable cephadm
            dashboard_port
            add_osd
            add_filesystem
            firewall
            install -d -m 0755 "$CEPH_VAR"
            touch "$CEPH_VAR/.bootstrapped"
            log "CephFS is running" ;;
        *) die "usage: ceph-bootstrap.sh [run|check|copies|firewall]" ;;
    esac
}

[[ "${BASH_SOURCE[0]}" != "$0" ]] || main "$@"
