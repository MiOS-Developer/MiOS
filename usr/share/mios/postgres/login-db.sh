#!/usr/bin/env bash
# AI-hint: Runs the login database in its container: one machine is in charge, the others hold a copy. Below three voting machines it decides at every start which one this is, and steps back when another machine took over; with three it hands the same data to Patroni, which then decides through the vote (mios-login-vote).
# AI-related: usr/libexec/mios/db/mios-login-db.py, usr/share/mios/mios.toml [shared_login], usr/share/containers/systemd/mios-login-db.container, tests/test-login-db.py, tests/test-login-db-patroni.py
# usage: login-db.sh [start | status | takeover | password <name>]      the last one reads the hash of a new password
# Two machines cannot outvote each other, so a copy takes over only by command. `server/first.sql` (the first people) makes a
# new, empty database; without it none is ever made, so a machine that lost its disk cannot start a second one.
# ../patroni.yml exists only with three voters (mios-login-db.py). Then Patroni runs on the same data folder: the machine in
# charge is taken over as it is (Patroni's "convert a standalone"), and nothing is copied or made anew.
set -euo pipefail
cd "${LOGIN_DIR:-/login}/server"
export PGCONNECT_TIMEOUT=3
here() { psql -h "$PWD" -p "$(sed -n "s/^port = '\(.*\)'/\1/p" ../postgresql.conf)" -U postgres -d login -XAtqv ON_ERROR_STOP=1 "$@"; }
# Every takeover raises this number. Only the server in charge can tell it.
NUMBER="SELECT substr(pg_walfile_name(pg_current_wal_lsn()), 1, 8)"
PATRONI=../patroni.yml

# "<number> <connection text>" of the other machine that is in charge; nothing when none is or none answers.
in_charge() {
    while read -r link <&3; do
        if number=$(psql "$link" -XAtqc "$NUMBER" 2>/dev/null); then echo "$number $link"; fi
    done 3< ../others | sort | tail -1
}

# The number of the data here, as the server in charge would tell it.
mine() { printf %08X "$(pg_controldata -D data | sed -n "s/^Latest checkpoint's TimeLineID: *//p")"; }

copy() {
    echo "This machine holds a copy of the login database."
    rm -rf new
    pg_basebackup -D new -R -c fast -X stream -d "${1#* }"
    keep
    rm -rf data
    mv new data
}

# The data of a machine that was in charge is kept once, in before/.
keep() { if [ -d data ] && [ ! -e data/standby.signal ]; then rm -rf before; mv data before; fi; }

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
    # What a database made before needs too ([shared_login].upgrade). A failure changes nothing and stops nothing else.
    if [ -s ../upgrade.sql ] && ! here -f ../upgrade.sql >/dev/null 2>&1; then
        echo "The login database's upgrade did not run; it is tried again at the next start."
    fi
    while sleep "${LOGIN_CHECK_S:-10}" && kill -0 "$1" 2>/dev/null; do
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
    if [ -s "$PATRONI" ]; then patroni_start; fi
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
        mine=$(mine)
        if [[ "${other%% *}" > "$mine" ]]; then copy "$other"
        elif [ "${other%% *}" = "$mine" ]; then echo "Two machines have a login database of their own. This one does not start."; exit 1
        fi
    fi
    (watch $$ &)
    exec postgres -D data -c config_file="$PWD/../postgresql.conf"
}

# --- With three voters: Patroni -------------------------------------------------------------------------------------

pctl() { patronictl -c patroni.yml "$@"; }
setting() { python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])' patroni.yml "$1"; }

# "<role> <name>" of each member the vote knows; nothing when the vote has no database yet or cannot be asked.
members() {
    pctl list -f json 2>/dev/null | python3 -c 'import json, sys
for m in json.load(sys.stdin): print(m["Role"].replace(" ", "-"), m["Member"])'
}

# The vote knows this database once Patroni took over the first machine. Before that only the vote's answer counts as
# "no": a vote that cannot be asked says nothing, and then a copy does not start.
converted() { pctl list 2>/dev/null | grep -q '^+ Cluster: .* ([0-9]\{10,\})'; }
asked() { pctl list >/dev/null 2>&1; }

# Patroni's mark against taking over (nofailover): on a copy as [shared_login].takeover says, never on the machine whose
# data is in charge. Changed only when it differs, and then Patroni reads it again.
mark() {
    local want=$1 now
    now=$(sed -n 's/^ *"nofailover": \(true\|false\).*/\1/p' patroni.yml)
    [ "$now" = "$want" ] && return 0
    sed -i "s/^\( *\"nofailover\": \)\(true\|false\)/\1$want/" patroni.yml
    if [ -s patroni.pid ]; then kill -HUP "$(cat patroni.pid)" 2>/dev/null || true; fi
}

patroni_start() {
    local other mine leader
    rm -f patroni.pid taking-over
    cp "$PATRONI" patroni.yml
    if [ ! -s data/PG_VERSION ]; then
        if converted; then rm -rf data; echo "This machine gets a copy of the login database from the machine in charge."
        elif [ -s first.sql ]; then create
        else echo "No machine is in charge of the login database yet."; exit 1
        fi
    elif ! converted; then
        if ! asked; then echo "The vote cannot be asked yet. Patroni starts when it answers."; exit 1; fi
        if [ -e data/standby.signal ]; then
            echo "This copy waits until the machine in charge has started Patroni."; exit 1
        fi
        other=$(in_charge) mine=$(mine)
        if [[ "${other%% *}" > "$mine" ]]; then echo "Another machine is in charge; Patroni starts there first."; exit 1
        elif [ "${other%% *}" = "$mine" ]; then echo "Two machines have a login database of their own. This one does not start."; exit 1
        fi
        echo "Patroni takes over the login database as it is."
    elif [ ! -e data/standby.signal ]; then
        leader=$(members | sed -n 's/^Leader //p')
        if [ -n "$leader" ] && [ "$leader" != "$(setting name)" ]; then
            echo "$leader is in charge now. What this machine had is kept in before/, and it gets a new copy."
            keep
        fi
    fi
    if [ -s data/PG_VERSION ] && [ ! -e data/standby.signal ]; then mark false; fi
    echo $$ > patroni.pid
    (patroni_watch $$ &)
    exec patroni patroni.yml
}

# Makes the machines' roles where this machine is in charge, once each time it becomes so, and keeps the mark right.
patroni_watch() {
    local applied="" now copy
    copy=$(sed -n 's/^ *"nofailover": \(true\|false\).*/\1/p' "$PATRONI")
    while sleep "${LOGIN_CHECK_S:-10}" && kill -0 "$1" 2>/dev/null; do
        now=$(here -c "SELECT CASE WHEN pg_is_in_recovery() THEN 'copy' ELSE substr(pg_walfile_name(pg_current_wal_lsn()), 1, 8) END" 2>/dev/null) || continue
        if [ "$now" = copy ]; then
            if [ ! -e taking-over ]; then mark "$copy"; fi
        else
            mark false
            if [ "$now" != "$applied" ] && here -f ../machines.sql >/dev/null 2>&1; then
                applied=$now
                # [shared_login].upgrade, as watch() runs it without Patroni; a failure changes nothing and stops nothing else.
                if [ -s ../upgrade.sql ] && ! here -f ../upgrade.sql >/dev/null 2>&1; then
                    echo "The login database's upgrade did not run; it is tried again when this machine is in charge next."
                fi
            fi
        fi
    done
}

patroni_status() {
    echo "Patroni decides who is in charge, with the vote of three machines."
    pctl list || echo "The vote cannot be asked from here."
}

patroni_takeover() {
    local me leader
    me=$(setting name)
    leader=$(members | sed -n 's/^Leader //p')
    if [ "$leader" = "$me" ]; then echo "This machine is already in charge."; return; fi
    touch taking-over
    trap 'rm -f taking-over' EXIT
    mark false
    for _ in $(seq 60); do      # until the vote knows that this machine may be chosen
        if pctl list -e -f json 2>/dev/null | python3 -c 'import json, sys
sys.exit(not any(m["Member"] == sys.argv[1] and not (m.get("Tags") or {}).get("nofailover") for m in json.load(sys.stdin)))' "$me"; then break; fi
        sleep 1
    done
    if [ -n "$leader" ]; then pctl switchover --candidate "$me" --force
    else pctl failover --candidate "$me" --force
    fi
    for _ in $(seq 60); do
        if [ "$(members | sed -n 's/^Leader //p')" = "$me" ] && [ "$(here -c 'SELECT pg_is_in_recovery()' 2>/dev/null)" = f ]; then
            echo "This machine is in charge now."; return
        fi
        sleep 1
    done
    echo "Patroni did not make this machine the one in charge. See: login-db.sh status"; exit 1
}

# ---------------------------------------------------------------------------------------------------------------------

status() {
    if [ -s "$PATRONI" ]; then patroni_status
    elif [ "$(here -c 'SELECT pg_is_in_recovery()')" = f ]; then echo "In charge of the login database."
    else echo "Holds a copy of the login database. $(here -c "SELECT coalesce((SELECT 'It is up to date.' FROM pg_stat_wal_receiver WHERE status = 'streaming'), 'The machine in charge does not answer.')")"
    fi
    here -c "SELECT count(*) || ' people, ' || (SELECT count(*) FROM portal_session) || ' logins and program tokens' FROM account"
    if [ ! -s "$PATRONI" ]; then here -c "SELECT 'A copy on ' || usename || ': ' || state FROM pg_stat_replication"; fi
}

takeover() {
    if [ -s "$PATRONI" ]; then patroni_takeover; return; fi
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
