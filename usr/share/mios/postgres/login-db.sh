#!/usr/bin/env bash
# AI-hint: Runs the login database in its container: one machine is in charge, the others hold a copy. Decides at every start which one this is, and steps back when another machine took over.
# AI-related: usr/libexec/mios/db/mios-login-db.py, usr/share/mios/mios.toml [shared_login], usr/share/containers/systemd/mios-login-db.container, tests/test-login-db.py
# usage: login-db.sh [start | status | takeover | password <name>]      the last one reads the hash of a new password
# Two machines cannot outvote each other, so a copy takes over only by command. `server/first.sql` (the first people) makes a
# new, empty database; without it none is ever made, so a machine that lost its disk cannot start a second one.
set -euo pipefail
cd "${MIOS_LOGIN_DIR:-/login}/server"
export PGCONNECT_TIMEOUT=3
here() { psql -h "$PWD" -p "$(sed -n "s/^port = '\(.*\)'/\1/p" ../postgresql.conf)" -U postgres -d login -XAtqv ON_ERROR_STOP=1 "$@"; }
# Every takeover raises this number. Only the server in charge can tell it.
NUMBER="SELECT substr(pg_walfile_name(pg_current_wal_lsn()), 1, 8)"

# "<number> <connection text>" of the other machine that is in charge; nothing when none is or none answers.
in_charge() {
    while read -r link <&3; do
        if number=$(psql "$link" -XAtqc "$NUMBER" 2>/dev/null); then echo "$number $link"; fi
    done 3< ../others | sort | tail -1
}

copy() {
    echo "This machine holds a copy of the login database."
    rm -rf new
    pg_basebackup -D new -R -c fast -X stream -d "${1#* }"
    if [ -d data ] && [ ! -e data/standby.signal ]; then rm -rf before; mv data before; fi      # it was in charge: kept once
    rm -rf data
    mv new data
}

create() {
    rm -rf new
    initdb -D new -U postgres -A trust -E UTF8 --locale C >/dev/null
    pg_ctl -D new -w -o "-c listen_addresses= -c port=1 -c unix_socket_directories='$PWD'" start >/dev/null
    psql -h "$PWD" -p 1 -U postgres -d postgres -Xqv ON_ERROR_STOP=1 -c 'CREATE DATABASE login'
    psql -h "$PWD" -p 1 -U postgres -d login -Xqv ON_ERROR_STOP=1 -f ../tables.sql -f first.sql
    pg_ctl -D new -m fast -w stop >/dev/null
    mv new data
    rm first.sql
    echo "The login database is made."
}

# Looks every few seconds whether this server still may do what it does. Stopping it starts it again, and then it decides anew.
watch() {
    local lost=0 mine other
    until here -f ../machines.sql >/dev/null 2>&1; do sleep 1; kill -0 "$1" 2>/dev/null || return 0; done
    while sleep "${MIOS_LOGIN_CHECK_S:-10}" && kill -0 "$1" 2>/dev/null; do
        mine=$(here -c "SELECT CASE WHEN NOT pg_is_in_recovery() THEN 'in charge' WHEN EXISTS (SELECT 1 FROM pg_stat_wal_receiver WHERE status = 'streaming') THEN 'copy' END" 2>/dev/null) || continue
        if [ "$mine" = copy ]; then lost=0; continue; fi
        other=$(in_charge)
        if [ "$mine" = "in charge" ]; then
            if [[ "${other%% *}" > "$(here -c "$NUMBER")" ]]; then break; fi
        elif [ -n "$other" ]; then lost=$((lost + 1)); if [ "$lost" = 3 ]; then break; fi
        fi
    done
    echo "Another machine is in charge of the login database now."
    pg_ctl -D data -m fast stop >/dev/null
}

start() {
    local other mine
    other=$(in_charge)
    if [ ! -s data/PG_VERSION ]; then
        if [ -n "$other" ]; then copy "$other"
        elif [ -s first.sql ]; then create
        else echo "No machine is in charge of the login database yet."; exit 1
        fi
    elif [ -e data/standby.signal ]; then
        if [ -n "$other" ]; then copy "$other"; fi
    else
        mine=$(printf %08X "$(pg_controldata -D data | sed -n "s/^Latest checkpoint's TimeLineID: *//p")")
        if [[ "${other%% *}" > "$mine" ]]; then copy "$other"
        elif [ "${other%% *}" = "$mine" ]; then echo "Two machines have a login database of their own. This one does not start."; exit 1
        fi
    fi
    (watch $$ &)
    exec postgres -D data -c config_file="$PWD/../postgresql.conf"
}

status() {
    if [ "$(here -c 'SELECT pg_is_in_recovery()')" = f ]; then echo "In charge of the login database."
    else echo "Holds a copy of the login database. $(here -c "SELECT coalesce((SELECT 'It is up to date.' FROM pg_stat_wal_receiver WHERE status = 'streaming'), 'The machine in charge does not answer.')")"
    fi
    here -c "SELECT count(*) || ' people, ' || (SELECT count(*) FROM portal_session) || ' logins and program tokens' FROM account"
    here -c "SELECT 'A copy on ' || usename || ': ' || state FROM pg_stat_replication"
}

takeover() {
    if [ "$(here -c 'SELECT pg_is_in_recovery()')" = f ]; then echo "This machine is already in charge."; return; fi
    if [ -n "$(in_charge)" ]; then
        echo "The other machine is still in charge. Stop it there first: sudo systemctl stop mios-login-db"
        exit 1
    fi
    pg_ctl -D data -w promote >/dev/null
    here -c CHECKPOINT      # saves the new number, so a crash now cannot hide it
    echo "This machine is in charge now. The other one becomes the copy when it starts again."
}

# Signs the person out everywhere: a login belongs to the password it was made with.
password() { here -v name="${1:?}" -v hash="$(cat)" <<< "UPDATE account SET password_hash = :'hash' WHERE name = :'name' RETURNING name || ' has a new password.'"; }

"${@:-start}"
