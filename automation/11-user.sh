#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Configures PAM via authselect, creates the primary system user with fixed UID 1000, and assigns group memberships (wheel, libvirt, ...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=usr/lib/mios/log.sh
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

mios_log "'MiOS' ${MIOS_VERSION:-} user & authentication"

# A live install (mios-install on a running host: MIOS_LIVE_APPLY=1) keeps that host's
# UID-1000 login as the operator. Its account, PAM stack, password and file modes stay as
# they are; only the MiOS groups and the container ID ranges are added.
_live_operator=""
if [[ "${MIOS_LIVE_APPLY:-0}" == 1 ]]; then
    _live_operator="$(getent passwd 1000 | cut -d: -f1)"
    [[ -z "$_live_operator" ]] || mios_log "Live install: keeping operator ${_live_operator} (UID 1000)"
fi

mios_log "Configuring PAM via authselect"
if [[ -z "$_live_operator" ]] && command -v authselect &>/dev/null; then
    authselect select local --force 2>/dev/null || authselect select minimal --force 2>/dev/null || {
        mios_warn "Authselect select failed"
    }
    authselect apply-changes --force 2>/dev/null || authselect opt-out 2>/dev/null || true
fi

# Operator account + password come ONLY from the layered SSOT (vendor < host < user + mios.d,
# resolved for this build tree) or an explicit build input. No literal fallback: a missing
# value fails the build, naming the key (usr/libexec/mios/mios-credential).
_cred_bin=""
for _c in "${CTX:-}/usr/libexec/mios/mios-credential" "$(dirname "${BASH_SOURCE[0]}")/../usr/libexec/mios/mios-credential" /usr/libexec/mios/mios-credential; do
    [[ -f "$_c" ]] && { _cred_bin="$_c"; break; }
done
_ssot_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
_mios_cred() { # resolve against THIS tree's vendor SSOT (+ its etc/mios host tier) unless already retargeted
    [[ -n "$_cred_bin" ]] || { mios_err "mios-credential not found; cannot resolve SSOT credentials"; return 3; }
    if [[ -n "${MIOS_VENDOR_TOML:-}${MIOS_TOML:-}${MIOS_TOML_ROOT:-}" ]]; then
        python3 "$_cred_bin" "$@"
    else
        MIOS_TOML_ROOT="$_ssot_root" python3 "$_cred_bin" "$@"
    fi
}
# D0: an image bakes the operator's own credential or none. `bake-hash` takes only
# MIOS_USER_PASSWORD_HASH (alias MIOS_PASSWORD_HASH; the Containerfile secret
# mios_user_password_hash) or the operator tier's [identity].default_password, and refuses
# (exit 3) a vendor/host default, the retired literal, or a hash of either. With no operator
# credential the login is LOCKED ('!' in /etc/shadow), never given a default: the first boot /
# install sets it (mios-credential-apply.service -> `mios-credential apply` shadow surface).
# A supplied hash that is refused, or any other resolver failure, fails the build.
_mios_set_login_password() {
    local user="$1" pw_hash="" rc=0 field=""
    pw_hash="$(_mios_cred bake-hash)" || rc=$?
    if (( rc != 0 )); then
        if (( rc != 3 )) || [[ -n "${MIOS_USER_PASSWORD_HASH:-}${MIOS_PASSWORD_HASH:-}" ]]; then
            mios_err "The image password could not be baked (mios-credential bake-hash exit ${rc}) -- refusing a default"
            return 1
        fi
        usermod -p '!' "${user}" || { mios_err "Could not lock the password of ${user}"; return 1; }
        field="$(getent shadow "${user}" | cut -d: -f2)"
        [[ "$field" == '!'* ]] || { mios_err "The password of ${user} is not locked in /etc/shadow"; return 1; }
        mios_warn "No operator credential: ${user} is LOCKED (no password baked); it is set at first boot / install by mios-credential apply (shadow)"
        return 0
    fi
    [[ "$pw_hash" =~ ^\$6\$ ]] || { mios_err "Pw_hash is not sha512crypt"; return 1; }
    echo "${user}:${pw_hash}" | chpasswd -e || { mios_err "chpasswd failed for ${user}"; return 1; }
    if command -v chage >/dev/null 2>&1; then
        chage -d 0 "${user}" 2>/dev/null || true
    elif [[ -f /etc/shadow ]]; then
        sed -i -E "s/^(${user}:[^:]*):[0-9]*:(.*)/\1:0:\2/" /etc/shadow 2>/dev/null || true
    fi
    mios_ok "Operator password hash baked into /etc/shadow for ${user} (expired via chage -d 0 per ruling Q5)"
}
C_USER="${_live_operator:-${MIOS_IDENTITY_USERNAME:-}}"
if [[ -z "$C_USER" ]]; then
    C_USER="$(_mios_cred username)" || { mios_err "SSOT [identity].username unresolved -- refusing to create an account with a literal name"; exit 1; }
fi

# A Linux account name is also projected into sysusers/tmpfiles paths.
[[ "$C_USER" =~ ^[A-Za-z_][A-Za-z0-9_.-]*\$?$ ]] || { mios_err "Invalid SSOT Linux account name"; exit 1; }
if [[ -z "$_live_operator" && "$C_USER" == mios ]]; then
    mios_err "[identity].username cannot be mios: that is the system account of every MiOS machine"
    exit 1
fi

if [[ -n "$_live_operator" ]]; then
    for g in wheel libvirt kvm video render input dialout docker mios mios-hermes mios-ai mios-sys; do
        if getent group "$g" >/dev/null 2>&1; then usermod -aG "$g" "${C_USER}"; fi
    done
    install -D -m 0644 /dev/null "/var/lib/systemd/linger/${C_USER}" # its user services start at boot
else
mios_log "Creating login ${C_USER} (UID 1000) via sysusers"
cat <<EOF > /usr/lib/sysusers.d/15-mios-custom.conf
g ${C_USER} 1000
u ${C_USER} 1000:${C_USER} "'MiOS' Custom User" /var/home/${C_USER} /bin/bash
m ${C_USER} wheel
m ${C_USER} libvirt
m ${C_USER} kvm
m ${C_USER} video
m ${C_USER} render
m ${C_USER} input
m ${C_USER} dialout
m ${C_USER} docker
m ${C_USER} mios
m ${C_USER} mios-hermes
m ${C_USER} mios-ai
m ${C_USER} mios-sys
EOF
# Its home comes from /etc/skel on the first boot. Cursor and fonts are copies: a flatpak sandbox
# cannot follow a link into /usr. The linger marker keeps its user services running from boot.
_home="/var/home/${C_USER}"
cat <<EOF > /usr/lib/tmpfiles.d/15-mios-login.conf
C ${_home} 0755 ${C_USER} ${C_USER} - /etc/skel
Z ${_home} - ${C_USER} ${C_USER} -
d ${_home}/.cache 0755 ${C_USER} ${C_USER} -
d ${_home}/.cache/oh-my-posh 0755 ${C_USER} ${C_USER} -
d ${_home}/.config 0755 ${C_USER} ${C_USER} -
C ${_home}/.local/share/icons/Bibata-Modern-Classic 0755 ${C_USER} ${C_USER} - /usr/share/icons/Bibata-Modern-Classic
C ${_home}/.local/share/fonts/geist 0755 ${C_USER} ${C_USER} - /usr/share/fonts/geist
f /var/lib/systemd/linger/${C_USER} 0644 root root -
EOF

systemd-sysusers --root=/ 2>/dev/null || true

if ! getent passwd "${C_USER}" >/dev/null 2>&1; then
    mios_log "Sysusers did not create ${C_USER}"
    groupadd -g 1000 "${C_USER}" 2>/dev/null || groupadd "${C_USER}" 2>/dev/null || true
    useradd -u 1000 -g "${C_USER}" -m -d "/var/home/${C_USER}" -s /bin/bash "${C_USER}" 2>/dev/null || useradd -m -s /bin/bash "${C_USER}" 2>/dev/null || true
    for g in wheel libvirt kvm video render input dialout docker mios mios-hermes mios-ai mios-sys; do
        usermod -aG "$g" "${C_USER}" 2>/dev/null || true
    done
fi

fi

# The people in PostgreSQL on the build host: a new machine puts them into its own PostgreSQL.
if [[ -s /run/secrets/mios_people ]]; then
    install -D -m 0644 /run/secrets/mios_people /usr/share/mios/access/people.json
fi

# WSL opens its terminals as the login.
for _f in /etc/wsl.conf /usr/lib/wsl.conf; do
    if [[ -f "$_f" ]] && ! grep -qx "default=${C_USER}" "$_f"; then
        sed -i -E "s/^default=.*/default=${C_USER}/" "$_f"
    fi
done

if getent passwd "${C_USER}" >/dev/null; then
    home=$(getent passwd "${C_USER}" | cut -d: -f6)
    [[ -n "$_live_operator" ]] || passwd -u "${C_USER}" 2>/dev/null || true

    c_uid=$(id -u "${C_USER}" 2>/dev/null || echo 1000)
    alloc_bin="$(dirname "${BASH_SOURCE[0]}")/../usr/libexec/mios/mios-subuid-alloc"
    sub_line=""
    if [[ -x "${alloc_bin}" ]]; then
        sub_line=$("${alloc_bin}" --user "${C_USER}" --uid "${c_uid}" 2>/dev/null || true)
    elif [[ -f "${alloc_bin}" && -n "$(command -v python3 2>/dev/null || true)" ]]; then
        sub_line=$(python3 "${alloc_bin}" --user "${C_USER}" --uid "${c_uid}" 2>/dev/null || true)
    elif [[ -x /usr/libexec/mios/mios-subuid-alloc ]]; then
        sub_line=$(/usr/libexec/mios/mios-subuid-alloc --user "${C_USER}" --uid "${c_uid}" 2>/dev/null || true)
    fi

    if [[ -z "${sub_line}" ]]; then
        uid_base=$((100000 + (c_uid - 1000) * 65536))
        sub_line="${C_USER}:${uid_base}:65536"
    fi

    for subfile in /etc/subuid /etc/subgid; do
        install -d -m 0755 "$(dirname "$subfile")" 2>/dev/null || true
        if ! grep -qE "^${C_USER}:" "$subfile" 2>/dev/null; then
            echo "${sub_line}" >> "$subfile"
            mios_log "Added ${C_USER} -> ${subfile} (${sub_line})"
        fi
        chmod 0644 "$subfile" 2>/dev/null || true
    done

    if [[ -n "$_live_operator" ]]; then
        mios_log "Live install: the password of ${C_USER} is left unchanged"
    else
        _mios_set_login_password "${C_USER}" || exit 1
    fi
else
    mios_err "failed to create user ${C_USER}"
fi

chmod 440 /usr/lib/sudoers.d/10-mios-wheel 2>/dev/null || true
chmod 0644 /etc/sudoers.d/* /etc/fapolicyd/fapolicyd.rules 2>/dev/null || true

localedef -i C -f UTF-8 C.UTF-8 2>/dev/null || true
localedef -i en_US -f UTF-8 en_US.UTF-8 2>/dev/null || true
if [ -d /usr/lib/locale/C.utf8 ]; then
    rm -rf /usr/lib/locale/C.UTF-8 2>/dev/null || true
    ln -sf C.utf8 /usr/lib/locale/C.UTF-8
fi
if [ -f /usr/share/locale/locale.alias ]; then
    grep -q "C.UTF-8" /usr/share/locale/locale.alias 2>/dev/null || echo "C.UTF-8 C.utf8" >> /usr/share/locale/locale.alias
fi

mios_log "Fixing home directory ownership"
awk -F: '$3 >= 1000 && $3 < 65000 {print $1}' /etc/passwd | while read -r u; do
    if getent passwd "$u" >/dev/null 2>&1; then
        home=$(getent passwd "$u" | cut -d: -f6)
        if [ -d "$home" ]; then
            uid=$(id -u "$u"); gid=$(id -g "$u")
            mkdir -p "$home/.cache/oh-my-posh" "$home/.config" 2>/dev/null || true
            if [[ -n "$_live_operator" ]]; then
                chown "${uid}:${gid}" "$home/.cache" "$home/.cache/oh-my-posh" "$home/.config" 2>/dev/null || true
            else
                chown -R "${uid}:${gid}" "$home"
                chmod 0755 "$home" 2>/dev/null || true
                chmod -R 0755 "$home/.cache" "$home/.config" 2>/dev/null || true
            fi
        fi
    fi
done

mios_ok "User & authentication configured"
