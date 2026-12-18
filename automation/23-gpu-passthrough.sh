#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Configures GPU passthrough by symlinking systemd unit files for NVIDIA/AMD/Intel drivers into the multi-user.tar...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

# MIOS_NATIVE toggle (default on): the body is `miosd render-cdi --phase passthrough`; MIOS_NATIVE=0 keeps the legacy body below.
_miosd=""
for _c in "${MIOS_MIOSD_BIN:-}" /usr/libexec/mios/miosd \
          "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/src/mios-rs/target/release/miosd" \
          "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/src/mios-rs/target/debug/miosd"; do
    if [[ -n "$_c" && -x "$_c" ]]; then _miosd="$_c"; break; fi
done
_native=0
[[ "${MIOS_NATIVE:-1}" != 0 && -n "$_miosd" ]] && _native=1
mios_log "Enabling GPU passthrough services"

if [[ $_native -eq 1 ]]; then
    "$_miosd" render-cdi --root "${MIOS_ROOT:-/}" --phase passthrough
else

WANTS=/usr/lib/systemd/system/multi-user.target.wants
install -d -m 0755 "${WANTS}"

for svc in mios-gpu-status.service mios-gpu-nvidia.service mios-gpu-amd.service mios-gpu-intel.service; do
  if [[ -f "/usr/lib/systemd/system/${svc}" ]]; then
    ln -sf "../${svc}" "${WANTS}/${svc}"
    mios_ok "Enabled ${svc}"
  else
    mios_warn "${svc} missing from /usr/lib/systemd/system/"
  fi
done

if [[ -f /usr/lib/systemd/system/nvidia-cdi-refresh.path ]]; then
  ln -sf ../nvidia-cdi-refresh.path "${WANTS}/nvidia-cdi-refresh.path"
  mios_ok "Enabled nvidia-cdi-refresh.path"
fi

fi

if command -v semanage >/dev/null 2>&1 && [[ -d /etc/selinux/targeted ]]; then
  if semanage boolean -m --on container_use_devices 2>/dev/null; then
    mios_ok "SELinux boolean container_use_devices persisted"
  else
    mios_skip "semanage not operational; runtime service handles it"
  fi
fi

mios_ok "GPU passthrough units symlinked into multi-user.target.wants"
