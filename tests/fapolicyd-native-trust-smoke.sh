#!/usr/bin/env bash
# AI-hint: Boot smoke-test for a booted MiOS host: executes every native /usr/libexec/mios binary enrolled in fapolicyd file trust and fails on any fapolicyd execve denial, then checks the fapolicyd journal for denials naming them.
# AI-related: usr/lib/fapolicyd/mios-native-trust, automation/40-fapolicyd-trust.sh, /etc/fapolicyd/trust.d/mios-libexec, fapolicyd.service
# Run as root on the booted image (not in a build container): fapolicyd must be
# active, or nothing this test executes proves trust. Each binary is started with
# --version and killed immediately after execve succeeds, so no daemon runs.
set -euo pipefail

ROOT="${MIOS_SMOKE_ROOT:-/}"
HELPER="${MIOS_NATIVE_TRUST_HELPER:-/usr/lib/fapolicyd/mios-native-trust}"
[[ -r "$HELPER" ]] || { echo "[fapolicyd-smoke] missing $HELPER" >&2; exit 1; }

since="$(date '+%Y-%m-%d %H:%M:%S')"
python3 "$HELPER" verify --root "$ROOT"
python3 "$HELPER" smoke --root "$ROOT" --require-active

# A denial the exec path did not surface (e.g. a later open) still lands in the journal.
mapfile -t trusted < <(python3 "$HELPER" list --root "$ROOT" | cut -f1)
denials="$(journalctl -u fapolicyd.service --since "$since" --no-pager -o cat 2>/dev/null \
    | grep -F 'dec=deny' || true)"
bad=0
for path in "${trusted[@]}"; do
    if [[ -n "$denials" ]] && grep -qF "path=$path" <<<"$denials"; then
        echo "[fapolicyd-smoke] fapolicyd denied $path:" >&2
        grep -F "path=$path" <<<"$denials" >&2
        bad=1
    fi
done
[[ "$bad" -eq 0 ]] || exit 1
echo "[fapolicyd-smoke] every native /usr/libexec/mios binary executed with no fapolicyd denial"
