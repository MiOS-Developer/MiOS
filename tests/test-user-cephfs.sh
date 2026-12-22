#!/usr/bin/env bash
# AI-hint: Checks the units that snapshot each user's CephFS subvolume every hour; the tool itself is tested in its Rust module.
# AI-doc: usr/share/doc/mios/manual/ch73-cephfs-user-subvolumes.md
# AI-related: src/mios-rs/mios-runtime/src/port/mios_user_cephfs.rs

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SERVICE_UNIT="${ROOT_DIR}/usr/lib/systemd/system/mios-user-snapshot@.service"
TIMER_UNIT="${ROOT_DIR}/usr/lib/systemd/system/mios-user-snapshot@.timer"

[ -f "${SERVICE_UNIT}" ] || { echo "FAIL: Missing service unit"; exit 1; }
[ -f "${TIMER_UNIT}" ] || { echo "FAIL: Missing timer unit"; exit 1; }
grep -q "ExecStart=/usr/libexec/mios/mios-user-cephfs snapshot" "${SERVICE_UNIT}" || { echo "FAIL: the service does not take a snapshot"; exit 1; }
grep -q "OnCalendar=hourly" "${TIMER_UNIT}" || { echo "FAIL: the timer is not hourly"; exit 1; }
echo "PASS: the snapshot service and its hourly timer are present"
