#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Bakes the [firewall] openings, tailnet only, via miosd firewall-ports (firewall-offline-cmd): service mios-services holds [firewall].open_ports; it and [firewall].tailnet_services are admitted from the tailnet ranges alone. Only AdGuard DNS and the LAN PXE hub stay plain.
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=usr/lib/mios/log.sh
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

source "$(dirname "$0")/lib/common.sh"

mios_log "Baking the tailnet-only firewalld openings for 'MiOS' services"

# Absolute path, never `command -v`: miosd installs to /usr/libexec/mios, which
# is not on PATH at bake time, so the lookup this replaced could never succeed
# and the branch below it was dead on every build (task_962).
_here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
_miosd=""
for _c in "${MIOS_MIOSD_BIN:-}" \
          /usr/libexec/mios/miosd \
          "$_here/../src/mios-rs/target/release/miosd" \
          "$_here/../src/mios-rs/target/debug/miosd"; do
    if [ -n "$_c" ] && [ -x "$_c" ]; then _miosd="$_c"; break; fi
done

if [ -z "$_miosd" ]; then
    mios_err "Native miosd is required to configure firewall ports (task_962)"
    exit 1
fi

# Fail closed before entering the native backend if the required projection is
# absent or a firewall port key cannot resolve to a numeric [ports] value.
if [ "${MIOS_FIREWALL_OPEN_PORTS+x}" != x ]; then
    mios_err "MIOS_FIREWALL_OPEN_PORTS is not set: the [firewall] projection is absent"
    exit 1
fi

for _spec in "MIOS_FIREWALL_OPEN_PORTS:${MIOS_FIREWALL_OPEN_PORTS}" \
             "MIOS_FIREWALL_OPEN_UDP_PORTS:${MIOS_FIREWALL_OPEN_UDP_PORTS:-}"; do
    _var=${_spec%%:*}
    _keys=${_spec#*:}
    _keys=${_keys//,/ }
    read -r -a _key_list <<< "$_keys"
    for _key in "${_key_list[@]}"; do
        if [[ ! "$_key" =~ ^[A-Za-z0-9_]+$ ]]; then
            mios_err "${_var} contains invalid [ports] key '${_key}'"
            exit 1
        fi
        _port_var="MIOS_PORTS_${_key^^}"
        _port=${!_port_var-}
        if [[ ! "$_port" =~ ^[0-9]{1,5}$ ]]; then
            mios_err "${_var} key '${_key}' requires numeric ${_port_var}"
            exit 1
        fi
        if (( 10#$_port < 1 || 10#$_port > 65535 )); then
            mios_err "${_var} key '${_key}' requires ${_port_var} in the range 1..65535"
            exit 1
        fi
    done
done

"$_miosd" firewall-ports
mios_ok "Baked the tailnet-only firewalld openings via miosd"

