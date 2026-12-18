#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Projects [units.*] onto usr/lib/systemd/system per unit family, choosing the compiled mios-unit-gen or the Python reference tools/mios-unit-ref.py from [migration].use_rust_unit_gen and [migration.unit_families].<family>s.
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
type mios_log >/dev/null 2>&1 || { mios_log() { echo "[33b] $*"; }; mios_err() { echo "[33b] ERROR: $*" >&2; }; mios_ok() { echo "[33b] $*"; }; }

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="${MIOS_ROOT:-${MIOS_UNIT_GEN_ROOT:-$(cd "${SCRIPT_DIR}/.." && pwd)}}"
REF="${MIOS_UNIT_REF:-${SCRIPT_DIR}/../tools/mios-unit-ref.py}"
DEST="${MIOS_UNIT_DEST:-${ROOT}/usr/lib/systemd/system}"

declare -A HOW=()
while read -r fam how; do HOW[$fam]="$how"; done < <(python3 "$REF" plan --root "$ROOT")
py_fams=""; rust_fams=""
for fam in "${!HOW[@]}"; do
    if [[ "${HOW[$fam]}" == python ]]; then py_fams+="${py_fams:+,}$fam"; else rust_fams+="${rust_fams:+,}$fam"; fi
done
mios_log "unit generation: rust=[${rust_fams}] python=[${py_fams}]"

if [[ -n "$rust_fams" ]]; then
    _bin=""
    for _c in "${MIOS_UNIT_GEN_BIN:-}" /usr/bin/mios-unit-gen /usr/libexec/mios/mios-unit-gen; do
        if [[ -n "$_c" && -x "$_c" ]]; then _bin="$_c"; break; fi
    done
    [[ -n "$_bin" ]] || { mios_err "compiled mios-unit-gen not found for families [${rust_fams}]; set [migration].use_rust_unit_gen=false (or the family key) to use the Python reference"; exit 1; }
    scratch="$(mktemp -d)"; trap 'rm -rf "$scratch"' EXIT
    mkdir -p "$scratch/usr/share/mios"
    cp "$ROOT/usr/share/mios/mios.toml" "$scratch/usr/share/mios/mios.toml"
    # Clean environment: exported MIOS_* values must not bake into generated units.
    env -i PATH=/usr/bin:/bin MIOS_ROOT="$scratch" "$_bin" --write >/dev/null
    while IFS= read -r -d '' f; do
        rel="${f#"$scratch/usr/lib/systemd/system/"}"
        unit="${rel%%/*}"; unit="${unit%.d}"; fam="${unit##*.}"
        [[ -n "${HOW[$fam]:-}" ]] || fam=other
        [[ "${HOW[$fam]}" == rust ]] || continue
        if ! cmp -s "$f" "$DEST/$rel"; then
            mkdir -p "$(dirname "$DEST/$rel")"; cp "$f" "$DEST/$rel.mios-unit-gen.tmp"; mv "$DEST/$rel.mios-unit-gen.tmp" "$DEST/$rel"
        fi
    done < <(find "$scratch/usr/lib/systemd/system" -type f -print0)
fi

if [[ -n "$py_fams" ]]; then
    python3 "$REF" render --root "$ROOT" --out "$DEST" --families "$py_fams" \
        || { mios_err "Python reference refused a unit in [${py_fams}]; keep that family on the compiled generator"; exit 1; }
fi
mios_ok "units projected into ${DEST}"
