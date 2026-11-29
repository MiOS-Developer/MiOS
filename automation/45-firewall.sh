#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Bake-time check of the declarative nftables container isolation (mios-firewall-isolate --apply --dry-run): a declared [network.firewall.container_matrix] port_key that does not resolve fails the bake. Firewalld openings are not made here: miosd firewall-ports (step 44) and mios-firewall-ports.service open [firewall] tailnet only.
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=usr/lib/mios/log.sh
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

source "$(dirname "$0")/lib/common.sh"

# This step used to write /usr/libexec/mios-firewall-init, a plain-port firewalld script that no unit or
# step ever ran. It is gone: [firewall] (tailnet only) is the one firewalld surface.

# Only a missing isolate is optional. A present one that cannot resolve a
# declared container_matrix port_key exits 78 naming it, and the bake fails.
if [ -x /usr/libexec/mios/mios-firewall-isolate ]; then
    /usr/libexec/mios/mios-firewall-isolate --apply --dry-run || exit $?
fi

mios_ok "Declarative nftables isolation verified"
