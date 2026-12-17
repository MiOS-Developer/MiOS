#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Configures the dynamic PostgreSQL-to-OS user account sync service, enabling live account mappings without the packag...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

source "$(dirname "$0")/lib/common.sh"

mios_log "PostgreSQL account sync service"

# On a live host the tree is the root, so source and target are one file: nothing to copy.
_install_from_tree() { [[ "${*: -2:1}" -ef "${*: -1}" ]] || install "$@"; }
install -d -m 0755 /usr/libexec/mios/
_install_from_tree -m 0755 "$(dirname "$0")/../usr/libexec/mios/mios-account-sync" /usr/libexec/mios/mios-account-sync

_install_from_tree -m 0755 "$(dirname "$0")/../usr/libexec/mios/mios-people" /usr/libexec/mios/mios-people
_install_from_tree -m 0755 "$(dirname "$0")/../usr/libexec/mios/mios-first-password" /usr/libexec/mios/mios-first-password
install -d -m 0755 /usr/lib/mios/
_install_from_tree -m 0644 "$(dirname "$0")/../usr/lib/mios/mios_people.py" /usr/lib/mios/mios_people.py

install -d -m 0755 /usr/lib/systemd/system/
_install_from_tree -m 0644 "$(dirname "$0")/../usr/lib/systemd/system/mios-account-sync.service" /usr/lib/systemd/system/mios-account-sync.service
for _unit in mios-people.service mios-people.timer; do
    _install_from_tree -m 0644 "$(dirname "$0")/../usr/lib/systemd/system/$_unit" "/usr/lib/systemd/system/$_unit"
done

# The people of mios.toml ([users.<name>], SSOT ADDS USERS). A mios.toml that cannot say who the people are (status 6)
# stops here. A refused entry (status 5) is reported and the installation goes on: mios-people leaves that person's
# rows as they are, so stopping here would only leave an overlay half done.
mios_log "People declared in mios.toml"
_people_status=0
python3 /usr/libexec/mios/mios-people --validate || _people_status=$?
case "$_people_status" in
    0) ;;
    5) mios_warn "mios.toml refuses a [users.<name>] entry (above): nothing changes for that person until it is fixed" ;;
    *) exit "$_people_status" ;;
esac

rm -f /etc/nss-pgsql.conf /etc/nss-pgsql-root.conf /etc/pam_pgsql.conf

if [ -f /etc/nsswitch.conf ]; then
    sed -i 's/ pgsql//g' /etc/nsswitch.conf
fi

for f in /etc/pam.d/system-auth /etc/pam.d/password-auth; do
    if [ -f "$f" ]; then
        sed -i '/pam_pgsql.so/d' "$f"
    fi
done

if [[ "${MIOS_ACCOUNTS_DB_BACKED:-false}" =~ ^(true|1|yes)$ ]]; then
    mios_log "Enable account-sync daemon"
    systemctl enable mios-account-sync.service || true
    systemctl enable mios-people.timer || true
    systemctl enable mios-userdb-render.timer || true
else
    mios_skip "account sync flag-gated off (db_backed=false)"
    systemctl disable mios-account-sync.service || true
    systemctl disable mios-people.timer || true
    systemctl disable mios-userdb-render.timer || true
fi
