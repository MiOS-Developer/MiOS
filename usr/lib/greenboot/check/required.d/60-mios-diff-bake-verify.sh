#!/usr/bin/bash
# AI-hint: Greenboot required gate that verifies the [greenboot].critical_services baked by a self-rebuilt (diff-baked) deployment are active, and only when a pending diff exists; on failure it records the failing set for fail.d/60-mios-diff-rollback.sh, which queues the rollback.
# AI-related: usr/lib/greenboot/fail.d/60-mios-diff-rollback.sh, usr/share/mios/mios.toml [greenboot], src/mios-rs/mios-tests/src/units_and_boot/greenboot.rs
set -uo pipefail

STATE_DIR="${MIOS_GB_STATE_DIR:-/var/lib/mios/greenboot}"
TOML="${MIOS_GB_TOML:-/usr/share/mios/mios.toml}"
OVERLAYS="${MIOS_GB_OVERLAYS:-/etc/mios/mios.toml}"
DIFF_DIR="${MIOS_GB_DIFF_DIR:-/var/lib/mios/diff-bake}"

if [[ ! -e /run/ostree-booted ]] && [[ "${GREENBOOT_FORCE:-0}" != "1" ]]; then
    echo "[greenboot] INFO: not booted under ostree/bootc -- skipping diff-bake verification"
    exit 0
fi

# Only a diff-baked deployment is gated: with no pending diff (the set fail.d quarantines) this
# boot carries no self-rebuilt change, and required.d must not hold an ordinary boot on the
# AI plane ([greenboot.required], task 3556).
shopt -s nullglob
pending=("$DIFF_DIR"/pending*)
shopt -u nullglob
if [[ ${#pending[@]} -eq 0 ]]; then
    echo "[greenboot] INFO: no pending diff-bake under $DIFF_DIR -- nothing to verify"
    exit 0
fi

# Resolve "<service> <unit>" pairs from the SSOT (later overlay files win).
mapfile -t PAIRS < <(python3 -I - "$TOML" $OVERLAYS <<'PY'
import sys, tomllib
cfg = {}
for p in sys.argv[1:]:
    try:
        with open(p, "rb") as fh:
            d = tomllib.load(fh).get("greenboot") or {}
    except (OSError, tomllib.TOMLDecodeError):
        continue
    cfg.update({k: v for k, v in d.items() if k != "probe"})
    cfg.setdefault("probe", {}).update(d.get("probe") or {})
probe = cfg.get("probe", {})
for svc in cfg.get("critical_services") or []:
    svc = str(svc).strip()
    if not svc:
        continue
    spec = probe.get(svc.replace("-", "_")) or probe.get(svc) or {}
    print(svc, spec.get("unit") or "mios-%s.service" % svc)
PY
)

if [[ ${#PAIRS[@]} -eq 0 ]]; then
    echo "[greenboot] ERROR: no critical services resolved from SSOT; refusing to pass vacuously" >&2
    exit 1
fi

failed=()
for pair in "${PAIRS[@]}"; do
    svc="${pair%% *}"; unit="${pair#* }"
    if systemctl is-active --quiet "$unit"; then
        echo "[greenboot] OK: $unit active"
    else
        echo "[greenboot] FAIL: $unit not active" >&2
        failed+=("$svc:$unit")
    fi
done

[[ -d "$STATE_DIR" ]] || { echo "[greenboot] ERROR: state directory not provisioned: $STATE_DIR" >&2; exit 1; }
if [[ ${#failed[@]} -eq 0 ]]; then
    rm -f "$STATE_DIR/diff-bake-failure" 2>/dev/null || true
    exit 0
fi
{ printf 'ts=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"; printf 'failed=%s\n' "${failed[*]}"; } > "$STATE_DIR/diff-bake-failure" 2>/dev/null || true
exit 1
