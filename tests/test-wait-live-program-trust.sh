#!/usr/bin/env bash
# AI-hint: Exercise exact active trust publication without a live security daemon.
set -euo pipefail
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -f -- "$tmp/program" "$tmp/fapolicyd-cli" "$tmp/polls" "$tmp/error"; rmdir -- "$tmp"' EXIT
export SCENARIO=delayed STATE="$tmp/polls" CHECKED_FILE="$tmp/program"
printf 'test-payload\n' > "$CHECKED_FILE"
export EXPECTED_SHA=$(sha256sum "$CHECKED_FILE" | cut -d' ' -f1)
export EXPECTED_SIZE=$(stat -c %s "$CHECKED_FILE")
cat > "$tmp/fapolicyd-cli" <<'MOCK'
#!/usr/bin/env bash
set -eu
case "$1" in
--check-status)
    n=0; [[ ! -f $STATE ]] || read -r n < "$STATE"
    n=$((n+1))
    printf '%s\n' "$n" > "$STATE"
    if [[ $SCENARIO == hang ]]; then exec sleep 15; fi
    if [[ $SCENARIO == unsupported ]]; then echo unsupported; exit 0; fi
    if [[ $SCENARIO == stale || ( $SCENARIO == delayed && $n == 1 ) ]]; then
        echo 'Trust database generation: 15 (effective since before)'
    else
        echo 'Trust database generation: 16 (effective since now)'
    fi
    ;;
--dump-db)
    case "$SCENARIO" in
      wrong-digest) printf 'filedb %s %s %064d\n' "$CHECKED_FILE" "$EXPECTED_SIZE" 0 ;;
      wrong-path) printf 'filedb %s.other %s %s\n' "$CHECKED_FILE" "$EXPECTED_SIZE" "$EXPECTED_SHA" ;;
      wrong-size) printf 'filedb %s 1 %s\n' "$CHECKED_FILE" "$EXPECTED_SHA" ;;
      failed-dump) printf 'filedb %s %s %s\n' "$CHECKED_FILE" "$EXPECTED_SIZE" "$EXPECTED_SHA"; exit 4 ;;
      *) printf 'filedb %s %s %s\n' "$CHECKED_FILE" "$EXPECTED_SIZE" "$EXPECTED_SHA" ;;
    esac
    ;;
*) exit 2;;
esac
MOCK
chmod 0755 "$tmp/fapolicyd-cli"
export PATH="$tmp:$PATH"
gate="$root/automation/support/wait-live-program-trust.sh"
"$gate" "$CHECKED_FILE" "$EXPECTED_SHA" 15 5 | grep -F 'generation 16'
[[ $(cat "$STATE") == 2 ]]
for SCENARIO in stale wrong-digest wrong-path wrong-size failed-dump hang; do
    if "$gate" "$CHECKED_FILE" "$EXPECTED_SHA" 15 2; then
        echo "unexpected admission: $SCENARIO" >&2; exit 1
    fi
done
if SCENARIO=unsupported "$gate" "$CHECKED_FILE" "$EXPECTED_SHA" 15 1 2>"$tmp/error"; then
    echo 'unexpected admission: unsupported CLI' >&2; exit 1
fi
grep -F 'No active trust generation reported' "$tmp/error"
rm -f -- "$tmp/error"
printf 'changed' >> "$CHECKED_FILE"
if "$gate" "$CHECKED_FILE" "$EXPECTED_SHA" 15 2; then
    echo 'unexpected admission: changed file' >&2; exit 1
fi
echo 'trust publication checks passed'
