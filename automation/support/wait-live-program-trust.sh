#!/usr/bin/env bash
# AI-hint: Read-only gate for a scoped MiOS live install after notifying fapolicyd.
# AI-related: automation/87-program-trust.sh, tests/test-wait-live-program-trust.sh
# Capture the active Trust database generation before the update request.
# fapolicyd-cli --update acknowledges a notification, not publication.
set -euo pipefail
export LC_ALL=C

if (( $# < 3 || $# > 4 )); then
    echo 'usage: wait-live-program-trust.sh ABSOLUTE_FILE SHA256 PREVIOUS_GENERATION [TIMEOUT_SECONDS]' >&2
    exit 2
fi
file=$1 digest=$2 before=$3 limit=${4:-25}
[[ $file == /* && $file != *[[:space:]]* && -f $file && ! -L $file &&
   $digest =~ ^[0-9a-f]{64}$ && $before =~ ^(0|[1-9][0-9]{0,8})$ &&
   $limit =~ ^([1-9]|[1-5][0-9]|60)$ ]] || exit 2
size=$(stat -c %s -- "$file")
check_file() { printf '%s  %s\n' "$digest" "$file" | sha256sum -c --status; }
check_file || exit 1

deadline=$((SECONDS + limit))
bounded() {
    local remaining=$((deadline - SECONDS))
    (( remaining > 0 )) || return 124
    timeout --kill-after=1 "$remaining" "$@"
}
status_seen=0
while (( SECONDS < deadline )); do
    generation=$(bounded fapolicyd-cli --check-status 2>/dev/null |
        awk '/^Trust database generation: [0-9]+ / {print $4}') || generation=
    [[ ! $generation =~ ^(0|[1-9][0-9]{0,8})$ ]] || status_seen=1
    if [[ $generation =~ ^(0|[1-9][0-9]{0,8})$ ]] && (( generation > before )) &&
        bounded fapolicyd-cli --dump-db 2>/dev/null |
            awk -v row="filedb $file $size $digest" '$0 == row { seen=1 } END { exit !seen }' &&
        check_file; then
        printf 'fapolicyd published exact file trust at generation %s\n' "$generation"
        exit 0
    fi
    (( SECONDS < deadline )) && sleep 1
done
if (( ! status_seen )); then
    echo 'No active trust generation reported: check fapolicyd status or CLI support' >&2
else
    echo 'No newer active trust database with the exact file tuple before the deadline' >&2
fi
exit 1
