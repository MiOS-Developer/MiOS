#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Shim: sshd drop-ins through miosd render-sshd; SELinux port label and sshd -t stay here (toggle [build.native_render].enable).
# AI-related: src/mios-rs/miosd/src/render_small.rs, usr/share/mios/mios.toml [build.native_render]
set -euo pipefail
# shellcheck source=usr/lib/mios/log.sh
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
_here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TOML_FILE="${MIOS_TOML:-/usr/share/mios/mios.toml}"
# Absolute path, never `command -v`: miosd is not on PATH at bake time.
_miosd=""
for _c in "${MIOS_MIOSD_BIN:-}" /usr/libexec/mios/miosd "$_here/../src/mios-rs/target/release/miosd" "$_here/../src/mios-rs/target/debug/miosd"; do
    if [ -n "$_c" ] && [ -x "$_c" ]; then _miosd="$_c"; break; fi
done
[ -n "$_miosd" ] || { mios_err "miosd not found -- cannot run sshd. Build it: cd src/mios-rs && cargo build --release --locked -p miosd"; exit 2; }
source "$_here/lib/common.sh"
_ssh_ports=("${MIOS_PORTS_SSH}")
if [[ -n "${MIOS_PORTS_SSH_WSL:-}" && "${MIOS_PORTS_SSH_WSL}" != "${MIOS_PORTS_SSH}" ]]; then
    _ssh_ports+=("${MIOS_PORTS_SSH_WSL}")
fi
mios_log "Pin host admin sshd to ${_ssh_ports[*]} via miosd render-sshd"
"$_miosd" render-sshd --toml "$TOML_FILE" --root /

# SELinux confines sshd to ssh_port_t: an enforcing host refuses to bind an unlabelled port.
if command -v semanage >/dev/null 2>&1 && command -v selinuxenabled >/dev/null 2>&1 && selinuxenabled; then
    _labelled="$(LC_ALL=C semanage port -l | awk '$1 == "ssh_port_t" && $2 == "tcp" { $1 = $2 = ""; print }' | tr -d ',')"
    for _p in "${_ssh_ports[@]}"; do
        if ! grep -qw -- "$_p" <<<"$_labelled"; then
            semanage port -a -t ssh_port_t -p tcp "$_p" 2>/dev/null \
                || semanage port -m -t ssh_port_t -p tcp "$_p"
            mios_ok "SELinux: tcp/${_p} labelled ssh_port_t"
        fi
    done
fi
install -d -m 0755 /etc/ssh/ssh_config.d

if command -v sshd >/dev/null 2>&1; then
    if sshd -t 2>/dev/null; then
        mios_ok "Sshd config valid; admin sshd will bind ${_ssh_ports[*]}"
        # A live install applies it now; an image picks it up on first boot.
        if [[ "${MIOS_LIVE_APPLY:-0}" == 1 ]] && systemctl is-active --quiet sshd.service; then
            systemctl reload-or-restart sshd.service
            mios_ok "sshd reloaded: listening on ${_ssh_ports[*]}"
        fi
    elif [[ "${MIOS_LIVE_APPLY:-0}" == 1 ]]; then
        mios_err "sshd -t rejects the configuration; the running sshd is left unchanged"
        exit 1
    else
        mios_skip "drop-in written; skipped sshd -t (host keys absent at build is normal)"
    fi
fi
