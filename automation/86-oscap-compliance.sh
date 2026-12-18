#!/usr/bin/env bash
# MIOS_APPLY_CLASS=bake-only
# AI-hint: BOOT-02 OpenSCAP scan-only build gate.
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail

for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/lib/common.sh"
source "${SCRIPT_DIR}/lib/packages.sh"

TOML="$(_resolve_mios_toml)" || { mios_skip "no mios.toml resolved -- gate disabled (no-op)"; exit 0; }

# Thin shim: [compliance] config read, datastream resolution, `oscap xccdf eval` and the
# severity verdict all live in `miosd compliance-gate` (src/mios-rs/miosd/src/compliance_gate.rs).
MIOSD="${MIOSD_BIN:-$(command -v miosd 2>/dev/null || true)}"
if [[ ! -x "$MIOSD" ]]; then
    # No binary: degrade open only while the gate is off; fail closed once opted in.
    if awk '/^\[compliance\]/{s=1;next} /^\[/{s=0} s&&/^enabled[[:space:]]*=[[:space:]]*true/{f=1} END{exit !f}' "$TOML"; then
        die "[39-oscap] [compliance].enabled=true but 'miosd' not found"
    fi
    mios_skip "[compliance].enabled != true -- scan-only gate disabled (no-op)"
    exit 0
fi

set +e
"$MIOSD" compliance-gate --toml "$TOML"
RC=$?
set -e
[[ "$RC" -eq 0 ]] || die "[39-oscap] compliance gate FAILED (rc=${RC})"
exit 0
