#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Re-emits usr/lib/systemd/system units and drop-ins from the [units.*] SSOT with the compiled mios-unit-gen.
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="${MIOS_UNIT_GEN_ROOT:-$(cd "${SCRIPT_DIR}/.." && pwd)}"

_bin=""
for _c in "${MIOS_UNIT_GEN_BIN:-}" \
          "${ROOT}/tools/native/target/release/mios-unit-gen" \
          /usr/libexec/mios/mios-unit-gen \
          /usr/bin/mios-unit-gen; do
    if [[ -n "$_c" && -x "$_c" ]]; then _bin="$_c"; break; fi
done
[[ -n "$_bin" ]] || { mios_err "native mios-unit-gen is required; build it: cd tools/native && cargo build -p mios-unit-gen"; exit 1; }

mios_log "Generating systemd units with mios-unit-gen from [units.*]"
# Clean environment: exported MIOS_* values must not bake into generated units.
env -i PATH=/usr/bin:/bin "$_bin" --write --root "$ROOT"
env -i PATH=/usr/bin:/bin "$_bin" --check --root "$ROOT" >/dev/null
mios_ok "systemd units generated into ${ROOT}/usr/lib/systemd/system via mios-unit-gen"
