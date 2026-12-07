# shellcheck shell=bash
# AI-hint: Register the layered SSOT GNOME RDP port with its existing SELinux type, without retagging another service or range.
# AI-related: automation/38-selinux.sh, usr/libexec/mios/mios-rdp, usr/share/mios/mios.toml [remote.gnome] [ports]
# AI-functions: _mios_selinux_tcp_matches, mios_selinux_rdp_port

_mios_selinux_tcp_matches() {
    awk -v wanted="$1" '
        $2 == "tcp" {
            type=$1; $1=""; $2=""; gsub(/[[:space:]]/, "", $0);
            count=split($0, ports, ",");
            for (i=1; i<=count; i++) {
                size=split(ports[i], bounds, "-");
                if (ports[i] !~ /^[0-9]+(-[0-9]+)?$/) continue;
                high=(size == 2 ? bounds[2] : bounds[1]);
                if (wanted >= bounds[1] && wanted <= high) print type " " ports[i];
            }
        }'
}

mios_selinux_rdp_port() {
    local getter="$1" key port all local_table matches local_matches type _range owned=0
    # WSL/PRoot and other SELinux-free guests have no port policy to register.
    command -v getenforce >/dev/null 2>&1 || return 0
    [[ "$(getenforce)" != Disabled ]] || return 0
    command -v semanage >/dev/null 2>&1 || return 1
    command -v sesearch >/dev/null 2>&1 || return 1
    key="$("$getter" remote.gnome port_key)" || return 1
    [[ "$key" =~ ^[a-z][a-z0-9_]*$ ]] || { echo 'GNOME RDP: invalid SSOT port key' >&2; return 1; }
    port="$("$getter" ports "$key")" || return 1
    [[ "$port" =~ ^[0-9]{1,5}$ ]] || { echo 'GNOME RDP: missing or invalid SSOT port' >&2; return 1; }
    port=$((10#$port))
    (( port > 0 && port <= 65535 )) || { echo 'GNOME RDP: SSOT port outside 1..65535' >&2; return 1; }
    # Do not install a new allow rule: the packaged daemon policy must already
    # permit binding its own type, including on a permissive host.
    matches="$(sesearch -A -s gnome_remote_desktop_t -t gnome_remote_desktop_port_t -c tcp_socket -p name_bind)" || return 1
    [[ "$matches" == *'allow '* && "$matches" == *name_bind* && "$matches" != *':False'* ]] || {
        echo 'GNOME RDP: native SELinux bind permission is absent' >&2; return 1;
    }
    all="$(semanage port -l)" || return 1
    local_table="$(semanage port -C -l)" || return 1
    matches="$(_mios_selinux_tcp_matches "$port" <<<"$all")"
    local_matches="$(_mios_selinux_tcp_matches "$port" <<<"$local_table")"
    while read -r type _range; do
        [[ -n "$type" ]] || continue
        if [[ "$type" != gnome_remote_desktop_port_t ]]; then
            echo "GNOME RDP: TCP $port has an existing local SELinux owner; preserving it" >&2
            return 1
        fi
    done <<<"$local_matches"
    [[ -n "$matches" ]] || { echo 'GNOME RDP: port policy lookup returned no range' >&2; return 1; }
    while read -r type _range; do
        case "$type" in
            gnome_remote_desktop_port_t) owned=1 ;;
            unreserved_port_t|ephemeral_port_t) ;;
            *) echo "GNOME RDP: TCP $port overlaps another service type; preserving it" >&2; return 1 ;;
        esac
    done <<<"$matches"
    (( owned == 0 )) || return 0
    # Never use -m: a different owner (including a range) is a conflict.
    semanage port -a -t gnome_remote_desktop_port_t -p tcp "$port" || return 1
}
