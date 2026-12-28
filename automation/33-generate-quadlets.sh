#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Generates Quadlets (.pod, .container, .network) from the mios.toml SSOT with miosd, then projects [units.*] onto usr/lib/systemd/system per unit family with mios-unit-gen or tools/mios-unit-ref.py ([migration]); --units-only skips the Quadlets.
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

generate_quadlets() {
    TOML_FILE="${MIOS_TOML:-${ROOT}/usr/share/mios/mios.toml}"
    OUT_DIR="${ROOT}/usr/share/containers/systemd"

    mios_log "Generating Quadlets with native mios-gen from ${TOML_FILE}"

    TARGET_DIR="${MIOS_QUADLET_DEPLOY_ROOT:-}/usr/share/containers/systemd"
    if [[ -n "${MIOS_QUADLET_DEPLOY_ROOT:-}" && ! -w "$TARGET_DIR" ]]; then
        mios_err "Quadlet deployment directory is not writable: $TARGET_DIR"
        exit 1
    fi
    if [[ -w "$TARGET_DIR" ]]; then
        OUT_DIR="$TARGET_DIR"
        # ucore-hci ships cockpit-ws.container (quay.io/cockpit/ws, --privileged, no User=). MiOS
        # runs Cockpit natively from [packages.cockpit] and core has none, so the Quadlet is dropped
        # rather than allowlisted in [security.privileged_quadlets].root (99-postcheck
        # UNPRIVILEGED-QUADLETS). Remove it after generation because that projection can recreate
        # the base image's copy. This phase still precedes bake-plan, which discovers every Quadlet
        # in this directory and validates it against [build.bake].core. The core profile runs no
        # bake-plan phase. Its bound-image link goes with it: a link without a Quadlet fails
        # 99-postcheck BOUND-IMAGES.
    fi

    # Absolute path, never `command -v`: miosd installs to /usr/libexec/mios, which
    # nothing puts on PATH at bake time, so the lookup this replaced could never
    # succeed and the branch below it was dead on every build (task_962).
    _miosd=""
    for _c in "${MIOS_MIOSD_BIN:-}" \
              /usr/bin/miosd \
              /usr/libexec/mios/miosd \
              "${ROOT}/src/mios-rs/target/release/miosd"; do
        if [[ -n "$_c" && -x "$_c" ]]; then _miosd="$_c"; break; fi
    done

    [[ -n "$_miosd" ]] || { mios_err "Native miosd is required; install the SSOT release catalog"; exit 1; }
    MIOS_ROOT="$ROOT" MIOS_VENDOR_TOML="$TOML_FILE" MIOS_POD_OUT="$OUT_DIR" "$_miosd" generate-quadlets
    if [[ -w "$TARGET_DIR" ]]; then
        mios_log "Removing the base image's privileged Cockpit container after Quadlet generation"
        rm -f "$TARGET_DIR/cockpit-ws.container" "${MIOS_QUADLET_DEPLOY_ROOT:-}/usr/lib/bootc/bound-images.d/cockpit-ws.container"
    fi
    mios_ok "Quadlets generated into ${OUT_DIR} via native mios-gen"
}

# Unit generation was its own phase (33b); it is folded in here so the phase count stays at the
# [legibility].max_automation_phases ceiling. MIOS_ROOT, MIOS_UNIT_REF, MIOS_UNIT_DEST and
# MIOS_UNIT_GEN_BIN keep their meaning.
generate_units() {
    UNIT_ROOT="${MIOS_ROOT:-$ROOT}"
    if [[ -z "${MIOS_UNIT_DEST:-}" && -z "${MIOS_ROOT:-}" && -n "${CTX:-}" && "$ROOT" == "$CTX" \
          && "$ROOT" != "/" && ( -f /run/.containerenv || -n "${container:-}" ) \
          && -w /usr/lib/systemd/system ]]; then
        UNIT_ROOT="/"
    fi
    REF="${MIOS_UNIT_REF:-${SCRIPT_DIR}/../tools/mios-unit-ref.py}"
    DEST="${MIOS_UNIT_DEST:-${UNIT_ROOT}/usr/lib/systemd/system}"

    declare -A HOW=()
    while read -r fam how; do HOW[$fam]="$how"; done < <(python3 "$REF" plan --root "$UNIT_ROOT")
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
        cp "$UNIT_ROOT/usr/share/mios/mios.toml" "$scratch/usr/share/mios/mios.toml"
        # env -i: exported MIOS_* values must not bake into the generated units.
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
        python3 "$REF" render --root "$UNIT_ROOT" --out "$DEST" --families "$py_fams" \
            || { mios_err "Python reference refused a unit in [${py_fams}]; keep that family on the compiled generator"; exit 1; }
    fi
    mios_ok "units projected into ${DEST}"
}

[[ "${1:-}" == --units-only ]] || generate_quadlets
generate_units
