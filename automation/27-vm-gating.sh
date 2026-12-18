#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Configures Hyper-V Enhanced Session support by enabling hv_sock, configuring gnome-remote-desktop for Wayland-native RDP via v...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

# MIOS_NATIVE toggle (default on): `miosd render-cdi --phase vm-gating` does the work; MIOS_NATIVE=0 keeps the legacy body.
_miosd=""
for _c in "${MIOS_MIOSD_BIN:-}" /usr/libexec/mios/miosd \
          "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/src/mios-rs/target/release/miosd" \
          "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/src/mios-rs/target/debug/miosd"; do
    if [[ -n "$_c" && -x "$_c" ]]; then _miosd="$_c"; break; fi
done
_native=0
[[ "${MIOS_NATIVE:-1}" != 0 && -n "$_miosd" ]] && _native=1
if [[ $_native -eq 1 ]]; then
    "$_miosd" render-cdi --root "${MIOS_ROOT:-/}" --phase vm-gating
    mios_ok "VM gating + Hyper-V Enhanced Session configured"
    exit 0
fi

mios_log "Chmod cockpit.socket.d/listen.conf, append hv_sock to modules-load.d/mios.conf, enable mios-hyperv-enhanced.service"

if [ -f /usr/lib/systemd/system/cockpit.socket.d/listen.conf ]; then
    chmod 644 /usr/lib/systemd/system/cockpit.socket.d/listen.conf
fi

mios_log "Hyper-V Enhanced Session"

if ! grep -q 'hv_sock' /usr/lib/modules-load.d/mios.conf 2>/dev/null; then
    echo "hv_sock" >> /usr/lib/modules-load.d/mios.conf
fi

systemctl enable mios-hyperv-enhanced.service 2>/dev/null || true

chmod +x /usr/libexec/mios-grd-setup 2>/dev/null || true

mios_ok "VM gating + Hyper-V Enhanced Session configured"
