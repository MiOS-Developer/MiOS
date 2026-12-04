#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Wires the admin sshd from SSOT: the [ports].ssh port, an include of the vendor drop-ins, and [ssh.ca] user-CA trust for [ssh].user.
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=usr/lib/mios/log.sh
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

source "$(dirname "$0")/lib/common.sh"

# The admin port, plus the SSH protocol port while [ports].ssh_wsl differs from it.
_ssh_ports=("${MIOS_PORTS_SSH}")
if [[ -n "${MIOS_PORTS_SSH_WSL:-}" && "${MIOS_PORTS_SSH_WSL}" != "${MIOS_PORTS_SSH}" ]]; then
    _ssh_ports+=("${MIOS_PORTS_SSH_WSL}")
fi
mios_log "Pin host admin sshd to ${_ssh_ports[*]} ([ports].ssh, [ports].ssh_wsl) via drop-in"

install -d -m 0755 /etc/ssh/sshd_config.d
printf 'Port %s\n' "${_ssh_ports[@]}" > /etc/ssh/sshd_config.d/09-mios-ssh-port.conf
chmod 0644 /etc/ssh/sshd_config.d/09-mios-ssh-port.conf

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

# Fedora's sshd reads only /etc/ssh/sshd_config.d, so it never saw the vendor drop-ins
# under /usr/lib/ssh/sshd_config.d (Law 1): route it there. sshd keeps the FIRST value it
# reads for a keyword, so 05 sorts ahead of the distro's drop-ins, and an admin overrides
# a MiOS value from a drop-in that sorts before 05.
mios_log "Route sshd to the vendor drop-ins in /usr/lib/ssh/sshd_config.d"
printf 'Include /usr/lib/ssh/sshd_config.d/*.conf\n' > /etc/ssh/sshd_config.d/05-mios-vendor.conf
chmod 0644 /etc/ssh/sshd_config.d/05-mios-vendor.conf

# [ssh].login_networks: one setting decides which networks may log in with a password. It sorts before 05, whose
# key-only policy covers every other address. An empty value removes the file again.
password_login_rules() { # NETWORKS, comma separated
    printf 'Match Address %s User *,!root\n' "$1"
    printf '    PasswordAuthentication yes\n    KbdInteractiveAuthentication yes\n    AuthenticationMethods any\nMatch all\n'
}
_password_dropin=/etc/ssh/sshd_config.d/04-mios-password-login.conf
if [[ -n "${MIOS_SSH_LOGIN_NETWORKS:-}" ]]; then
    password_login_rules "$MIOS_SSH_LOGIN_NETWORKS" > "$_password_dropin"
    chmod 0644 "$_password_dropin"
    mios_ok "sshd accepts passwords from ${MIOS_SSH_LOGIN_NETWORKS}"
else
    rm -f "$_password_dropin"
fi

# The MiOS user CA ([ssh.ca]). sshd trusts ca_file -- written at runtime by
# `mios-credential apply` (surface ssh_ca); absent means no CA -- only for a login that
# has a principals file. Only [ssh].user gets one, naming itself, so a CA certificate
# opens nothing else.
_ca_file="${MIOS_SSH_CA_CA_FILE:?[ssh.ca].ca_file is unset}"
_principals="${MIOS_SSH_CA_PRINCIPALS_DIR:?[ssh.ca].principals_dir is unset}"
_login="${MIOS_SSH_USER:?[ssh].user is unset}"
install -d -m 0755 /usr/lib/ssh/sshd_config.d "$_principals"
printf 'TrustedUserCAKeys %s\nAuthorizedPrincipalsFile %s/%%u\n' "$_ca_file" "$_principals" \
    > /usr/lib/ssh/sshd_config.d/20-mios-user-ca.conf
printf '%s\n' "$_login" > "${_principals}/${_login}"
chmod 0644 /usr/lib/ssh/sshd_config.d/20-mios-user-ca.conf "${_principals}/${_login}"
mios_ok "sshd trusts the [ssh.ca] user CA for ${_login} only"

install -d -m 0755 /etc/ssh/ssh_config.d
_host_cert="${MIOS_SSH_HOST_CA_HOST_CERT_FILE:-/etc/ssh/ssh_host_ed25519_key-cert.pub}"
_host_cert_dropin="${MIOS_SSH_HOST_CA_SSHD_DROPIN:-/etc/ssh/sshd_config.d/25-mios-host-cert.conf}"
if [[ -s "$_host_cert" ]]; then
    printf 'HostCertificate %s\n' "$_host_cert" > "$_host_cert_dropin"
    chmod 0644 "$_host_cert_dropin"
    mios_ok "sshd presents host certificate ${_host_cert}"
else
    rm -f "$_host_cert_dropin"
fi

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
