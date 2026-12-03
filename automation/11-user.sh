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
C_USER="${_live_operator:-${MIOS_IDENTITY_USERNAME:-}}"
if [[ -z "$C_USER" ]]; then
    C_USER="$(_mios_cred username)" || { mios_err "SSOT [identity].username unresolved -- refusing to create an account with a literal name"; exit 1; }
fi

# A Linux account name is also projected into sysusers/tmpfiles paths.
[[ "$C_USER" =~ ^[A-Za-z_][A-Za-z0-9_.-]*\$?$ ]] || { mios_err "Invalid SSOT Linux account name"; exit 1; }

_retarget_operator_tmpfiles() {
    python3 - "$C_USER" "$@" <<'PYTMPFILES'
import os, re, stat, sys
user = sys.argv[1]
if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_.-]*[$]?", user):
    raise ValueError("invalid Linux account name")
for path in sys.argv[2:]:
    try:
        source = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        try:
            st = os.fstat(source)
            if not stat.S_ISREG(st.st_mode):
                raise ValueError("tmpfiles source is not regular")
            with os.fdopen(source, "r", encoding="utf-8", closefd=False) as stream:
                before = stream.read()
        finally:
            os.close(source)
    except FileNotFoundError:
        continue
    rows = []
    for row in before.splitlines(keepends=True):
        fields = row.split(None, 6)
        if len(fields) >= 5 and not row.lstrip().startswith("#"):
            target = fields[1]
            if target == "/var/home/mios" or target.startswith("/var/home/mios/"):
                fields[1] = "/var/home/" + user + target[len("/var/home/mios"):]
                for index in (3, 4):
                    if fields[index] == "mios": fields[index] = user
                row = " ".join(x.rstrip("\n") for x in fields) + "\n"
            elif fields[0] == "f" and target == "/var/lib/systemd/linger/mios":
                fields[1] = "/var/lib/systemd/linger/" + user
                row = " ".join(x.rstrip("\n") for x in fields) + "\n"
        rows.append(row)
    after = "".join(rows)
    if after != before:
        temporary = path + ".mios-user.tmp"
        created = False
        try:
            descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, stat.S_IMODE(st.st_mode))
            created = True
            with os.fdopen(descriptor, "w", encoding="utf-8") as stream:
                stream.write(after)
            os.replace(temporary, path)
        finally:
            if created:
                try: os.unlink(temporary)
                except FileNotFoundError: pass
PYTMPFILES
}

if [[ -n "$_live_operator" ]]; then
    for g in wheel libvirt kvm video render input dialout docker mios-hermes mios-ai mios-sys; do
        if getent group "$g" >/dev/null 2>&1; then usermod -aG "$g" "${C_USER}"; fi
    done
else
mios_log "Creating user ${C_USER} via sysusers"
if [[ "${C_USER}" != "mios" ]]; then
    rm -f /usr/lib/sysusers.d/10-mios.conf /usr/lib/sysusers.d/50-mios-users.conf /etc/sysusers.d/10-mios.conf /etc/sysusers.d/50-mios-users.conf 2>/dev/null || true
    for _f in /usr/lib/sysusers.d/50-mios.conf /etc/sysusers.d/50-mios.conf; do
        [[ -f "$_f" ]] && sed -i -E '/^[gum][[:space:]]+mios[[:space:]]/d' "$_f"
    done
    _retarget_operator_tmpfiles /usr/lib/tmpfiles.d/50-mios.conf /etc/tmpfiles.d/50-mios.conf
    if getent passwd mios >/dev/null 2>&1; then
        userdel -f mios 2>/dev/null || true
    fi
    if getent group mios >/dev/null 2>&1; then
        groupdel mios 2>/dev/null || true
    fi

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
m ${C_USER} mios-hermes
m ${C_USER} mios-ai
m ${C_USER} mios-sys
EOF
fi

systemd-sysusers --root=/ 2>/dev/null || true

if ! getent passwd "${C_USER}" >/dev/null 2>&1; then
    mios_log "Sysusers did not create ${C_USER}"
    groupadd -g 1000 "${C_USER}" 2>/dev/null || groupadd "${C_USER}" 2>/dev/null || true
    useradd -u 1000 -g "${C_USER}" -m -d "/var/home/${C_USER}" -s /bin/bash "${C_USER}" 2>/dev/null || useradd -m -s /bin/bash "${C_USER}" 2>/dev/null || true
    for g in wheel libvirt kvm video render input dialout docker mios-hermes mios-ai mios-sys; do
        usermod -aG "$g" "${C_USER}" 2>/dev/null || true
    done
fi

fi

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
        # MIOS_USER_PASSWORD_HASH (alias MIOS_PASSWORD_HASH, the name build-mios.sh used to pass)
        # > [auth].password_hash > sha512-crypt of [identity].default_password. Fail closed.
        pw_hash="$(_mios_cred hash)" || { mios_err "SSOT password unresolved ([auth].password_hash / [identity].default_password) -- refusing a literal default"; exit 1; }
        if [[ "$pw_hash" =~ ^\$6\$ ]]; then
            echo "${C_USER}:${pw_hash}" | chpasswd -e
            if command -v chage >/dev/null 2>&1; then
                chage -d 0 "${C_USER}" 2>/dev/null || true
            elif [[ -f /etc/shadow ]]; then
                sed -i -E "s/^(${C_USER}:[^:]*):[0-9]*:(.*)/\1:0:\2/" /etc/shadow 2>/dev/null || true
            fi
            mios_ok "Password hash baked into /etc/shadow for ${C_USER} (expired via chage -d 0 per ruling Q5)"
        else
            mios_err "Pw_hash is not sha512crypt"
            exit 1
        fi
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
{ awk -F: '$3 >= 1000 && $3 < 65000 {print $1}' /etc/passwd; echo "mios"; } | sort -u | while read -r u; do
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
