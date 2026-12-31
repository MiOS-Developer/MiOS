#!/usr/bin/env bash
# AI-hint: Runs mios-ibus.service's own commands on a private session bus; PRECHECK, DAEMON, READY and OWNER come from the unit.
set -eu
eval "$PRECHECK"
eval "$DAEMON &"
export MAINPID=$!
trap 'kill "$MAINPID" 2>/dev/null || true; wait "$MAINPID" 2>/dev/null || true' EXIT
eval "$READY"
eval "$OWNER"
if (MAINPID=1; eval "$OWNER"); then exit 1; fi
if eval "$PRECHECK"; then exit 1; fi
kill -0 "$MAINPID"
# The portal remembers a failed start, so the daemon has to answer first.
ready=0
for _ in $(seq 25); do
    if timeout --kill-after=1 1 ibus list-engine >/dev/null 2>&1; then ready=1; break; fi
    sleep 0.1
done
test "$ready" = 1
gdbus call --session --timeout 3 --dest org.freedesktop.portal.IBus --object-path /org/freedesktop/IBus \
    --method org.freedesktop.IBus.Portal.CreateInputContext mios-ibus-test | grep '/org/freedesktop/IBus/InputContext_'
