#!/usr/bin/bash
# AI-hint: Greenboot fail.d hook (runs only after boot attempts are exhausted): preserves post-upgrade /etc edits as a restorable tarball, quarantines the offending diff, queues `bootc rollback`, and appends a rollback event to the journal log.
# AI-related: usr/lib/greenboot/check/required.d/60-mios-diff-bake-verify.sh, src/mios-rs/mios-tests/src/units_and_boot/greenboot.rs
# bootc rollback only reorders deployments: /etc edits made on the failing deployment are NOT merged
# into the previous one, so they are saved to $STATE_DIR/etc-restore/ first (restore with tar -C / -xpf).
set -uo pipefail

STATE_DIR="${MIOS_GB_STATE_DIR:-/var/lib/mios/greenboot}"
BOOTC="${MIOS_GB_BOOTC:-bootc}"
ETC_DIR="${MIOS_GB_ETC:-/etc}"
DIFF_DIR="${MIOS_GB_DIFF_DIR:-/var/lib/mios/diff-bake}"
EVENTS="$STATE_DIR/rollback-events.jsonl"

[[ -e /run/ostree-booted ]] || [[ "${GREENBOOT_FORCE:-0}" == "1" ]] || exit 0
[[ -d "$STATE_DIR/etc-restore" ]] || { echo "[greenboot] ERROR: /etc restore directory not provisioned: $STATE_DIR/etc-restore" >&2; exit 1; }

stamp="$(date -u +%Y%m%dT%H%M%SZ)"
reason="$(tr '\n' ' ' < "$STATE_DIR/diff-bake-failure" 2>/dev/null || true)"
[[ -n "$reason" ]] || reason="required greenboot check failed (see /var/log/greenboot.fail)"

# Current (failing) and target (previous) deployments, best effort.
status="$("$BOOTC" status --format=json 2>/dev/null || true)"
current="$(python3 -I -c 'import json,sys
d=json.load(sys.stdin).get("status",{}); b=d.get("booted") or {}; print((b.get("image") or {}).get("imageDigest",""))' <<<"$status" 2>/dev/null || true)"
target="$(python3 -I -c 'import json,sys
d=json.load(sys.stdin).get("status",{}); b=d.get("rollback") or {}; print((b.get("image") or {}).get("imageDigest",""))' <<<"$status" 2>/dev/null || true)"

# Preserve post-upgrade /etc as a separately restorable copy.
etc_tar="$STATE_DIR/etc-restore/etc-$stamp.tar.gz"
tar -C "$(dirname "$ETC_DIR")" -czpf "$etc_tar" "$(basename "$ETC_DIR")" 2>/dev/null && etc_saved=true || { etc_saved=false; etc_tar=""; }

# Quarantine the offending diff so it is not re-applied automatically.
quarantined=""
if [[ -d "$DIFF_DIR" ]]; then
    [[ -d "$DIFF_DIR/quarantine" ]] || { echo "[greenboot] ERROR: diff quarantine directory not provisioned: $DIFF_DIR/quarantine" >&2; exit 1; }
    for f in "$DIFF_DIR"/pending*; do
        [[ -e "$f" ]] || continue
        mv "$f" "$DIFF_DIR/quarantine/$(basename "$f").$stamp" && quarantined+="$(basename "$f") "
    done
fi

# Queue the rollback (takes effect on the next boot; greenboot reboots after fail.d).
if "$BOOTC" rollback >/dev/null 2>&1; then queued=true; else queued=false; fi

python3 -I - "$EVENTS" "$stamp" "$reason" "$current" "$target" "$etc_saved" "$etc_tar" "$quarantined" "$queued" <<'PY'
import json, sys
p, ts, reason, cur, tgt, saved, tar, q, queued = sys.argv[1:]
with open(p, "a", encoding="utf-8") as fh:
    fh.write(json.dumps({"event": "greenboot-rollback", "ts": ts, "reason": reason.strip(),
        "failed_deployment": cur, "restore_deployment": tgt, "etc_saved": saved == "true",
        "etc_restore_archive": tar, "quarantined": q.split(), "rollback_queued": queued == "true"}) + "\n")
PY
echo "[greenboot] rollback queued=$queued etc_archive=${etc_tar:-none}" >&2
exit 0
