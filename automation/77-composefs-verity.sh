#!/usr/bin/env bash
# MIOS_APPLY_CLASS=bake-only
# AI-hint: Configures the `prepare-root.conf` file by reading the `[security].composefs_mode` setting from `mios.toml` to ...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=/dev/null  # Resolve the repository or installed FHS logging library.
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
SCRIPT_DIR="${AUTOMATION_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)}"
source "${SCRIPT_DIR}/lib/common.sh"
source "${SCRIPT_DIR}/lib/packages.sh"

source "${SCRIPT_DIR}/lib/mios-toml-scalar.sh"

# Toggle shim (task_1644): [security].composefs_native hands sealing to
# `miosd seal-composefs`; `--check` verifies the posture instead of writing it.
_CHECK=""
[[ "${1:-}" == "--check" ]] && _CHECK="--check"
NATIVE="${MIOS_COMPOSEFS_NATIVE:-$(mios_toml_scalar security composefs_native)}"
if [[ "$NATIVE" =~ ^(true|TRUE|1|yes|YES)$ || -n "$_CHECK" ]]; then
    _miosd=""
    for _c in "${MIOS_MIOSD_BIN:-}" /usr/bin/miosd /usr/libexec/mios/miosd \
              "$(cd "$SCRIPT_DIR/.." && pwd)/src/mios-rs/target/release/miosd"; do
        if [[ -n "$_c" && -x "$_c" ]]; then _miosd="$_c"; break; fi
    done
    [[ -n "$_miosd" ]] || { mios_err "native miosd is required for seal-composefs"; exit 1; }
    exec "$_miosd" seal-composefs ${_CHECK:+"$_CHECK"}
fi

MODE="$(mios_toml_scalar security composefs_mode)"
MODE="${MODE:-verity}"
MASK_REMOUNT="$(mios_toml_scalar security mask_systemd_remount_fs)"
MASK_REMOUNT="${MASK_REMOUNT:-true}"

case "$MODE" in
    verity|yes|off) ;;
    *)
        mios_warn "Unknown composefs_mode='${MODE}', falling back to 'verity'"
        MODE="verity"
        ;;
esac

if [[ "$MODE" == "off" ]]; then
    mios_skip "composefs_mode=off -- honoring base image's prepare-root.conf"
    exit 0
fi

conf="${COMPOSEFS_CONF:-${COMPOSEFS_TARGET_CONF:-/usr/lib/ostree/prepare-root.conf}}"
if [[ -f "$conf" ]]; then
    if [[ ! -f "${conf}.orig" ]]; then
        mios_log "Backing up existing $conf -> ${conf}.orig"
        cp -a "$conf" "${conf}.orig"
    fi
fi

mios_log "Writing $conf with composefs mode=${MODE}"
# Render half: the mode-select surface [dotfiles.registry.prepare-root] owns the bytes
# (the tracked copy is gated against them by check_composefs_projection). The .orig
# backup above and the remount mask below stay here: they mutate the live root.
_render="${MIOS_DOTFILES_RENDER:-$(dirname "$SCRIPT_DIR")/usr/libexec/mios/mios-dotfiles-render}"
[[ -x "$_render" ]] || _render=/usr/libexec/mios/mios-dotfiles-render
install -d "$(dirname "$conf")"
"$_render" render prepare-root --mode "$MODE" --out "$conf"

if [[ -z "${COMPOSEFS_CONF:-}" && "$MODE" == "verity" && "$MASK_REMOUNT" =~ ^(true|TRUE|1|yes|YES)$ ]]; then
    etc_systemd="${SYSTEMD_ETC_DIR:-/etc/systemd/system}"
    if [[ "$etc_systemd" != "/etc/systemd/system" || -d /ostree || -d /sysroot/ostree || -f /run/.containerenv ]]; then
        mios_log "Masking systemd-remount-fs.service in $etc_systemd"
        install -d -m 0755 "$etc_systemd"
        ln -sf /dev/null "$etc_systemd/systemd-remount-fs.service"
    else
        mios_log "Skipping systemd-remount-fs.service mask on non-ostree mutable host root"
    fi
fi

mios_ok "Composefs mode=${MODE} configured"
