#!/usr/bin/env bash
# AI-hint: ROADMAP #2411 duplicate systemd unit parity gate. Asserts that any unit file present in both usr/share/mios/systemd/ and usr/lib/systemd/{system,user}/ is byte-identical, failing loudly on any divergence.
# AI-related: usr/share/mios/systemd/, usr/lib/systemd/system/, usr/lib/systemd/user/

set -euo pipefail

ROOT="${MIOS_DRIFT_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
SHARE_DIR="${ROOT}/usr/share/mios/systemd"
SYS_DIR="${ROOT}/usr/lib/systemd/system"
USR_DIR="${ROOT}/usr/lib/systemd/user"

[ -d "$SHARE_DIR" ] || exit 0

checked=0
failed=0

while IFS= read -r -d '' share_file; do
    rel="${share_file#"${SHARE_DIR}/"}"
    for target_root in "$SYS_DIR" "$USR_DIR"; do
        cand="${target_root}/${rel}"
        if [ -f "$cand" ]; then
            checked=$((checked + 1))
            if ! cmp -s "$share_file" "$cand"; then
                echo "[check-unit-duplicates] FAIL: diverged unit copies: usr/share/mios/systemd/${rel} != ${cand#"${ROOT}/"}" >&2
                failed=$((failed + 1))
            fi
        fi
    done
done < <(find "$SHARE_DIR" -type f -print0)

if (( failed > 0 )); then
    echo "[check-unit-duplicates] ${failed} diverged duplicate unit(s) found" >&2
    exit 1
fi

echo "[check-unit-duplicates] OK (${checked} duplicate unit pair(s) verified byte-identical)"
exit 0
