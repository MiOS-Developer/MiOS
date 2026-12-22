#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Bake-time check of the container isolation rules (miosd security isolation render): a [network.firewall.container_matrix] that names an unknown port or mode fails the bake. Nothing is loaded; mios-firewall.service does that at boot. Firewalld openings are not made here: miosd firewall-ports (step 44) and mios-firewall-ports.service open [firewall] tailnet only.
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=usr/lib/mios/log.sh
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

source "$(dirname "$0")/lib/common.sh"

# This step used to write /usr/libexec/mios-firewall-init, a plain-port firewalld script that no unit or
# step ever ran. It is gone: [firewall] (tailnet only) is the one firewalld surface.

_miosd=""
for _c in "${MIOS_MIOSD_BIN:-}" /usr/libexec/mios/miosd /usr/bin/miosd; do
    if [ -n "$_c" ] && [ -x "$_c" ]; then _miosd="$_c"; break; fi
done
if [ -z "$_miosd" ]; then mios_err "Native miosd is required to check the container isolation rules"; exit 1; fi
"$_miosd" security isolation render >/dev/null

mios_ok "Container isolation rules verified"
