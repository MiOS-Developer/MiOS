#!/usr/bin/env bash
# MIOS_APPLY_CLASS=bake-only
# AI-hint: Projects the sharded bake-plan files (.list) under /usr/lib/mios/bake/plan.d/ AI-related: usr/share/mios/mios.toml, to...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail

# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

_self="${BASH_SOURCE[0]}"
_self_dir="$(cd "$(dirname "$_self")" && pwd)"
ROOT="$(cd "$_self_dir/.." && pwd)"

source "$_self_dir/lib/common.sh" 2>/dev/null || {
    mios_warn "Lib/common.sh unavailable"
    exit 0
}

mios_log "Removing the base image's privileged Cockpit container"
# ucore-hci ships cockpit-ws.container (quay.io/cockpit/ws, --privileged, no User=). MiOS runs
# Cockpit natively from [packages.cockpit] and core has none, so the Quadlet is dropped rather
# than allowlisted in [security.privileged_quadlets].root (99-postcheck UNPRIVILEGED-QUADLETS).
# It goes before the plan is projected: mios-bake-plan discovers every Quadlet under
# /usr/share/containers/systemd and refuses an image missing from [build.bake].core.
# Its bound-image link goes with it: a link without a Quadlet fails 99-postcheck BOUND-IMAGES.
rm -f /usr/share/containers/systemd/cockpit-ws.container
rm -f /usr/lib/bootc/bound-images.d/cockpit-ws.container

mios_log "Projecting bake-plan lists from mios.toml SSOT"

# Deterministic epoch (task_2066): the plan is projected under the same
# SOURCE_DATE_EPOCH the one native build step (55-native-build.sh) uses, keyed
# off the commit time. This phase only EXECs prebuilt binaries; it never runs
# cargo, so a missing binary is a hard failure, not a compile.
if [[ -z "${SOURCE_DATE_EPOCH:-}" ]]; then
    SOURCE_DATE_EPOCH="$(git -C "$ROOT" log -1 --format=%ct 2>/dev/null || true)"
fi
if ! [[ "${SOURCE_DATE_EPOCH:-}" =~ ^[0-9]+$ ]]; then
    mios_err "SOURCE_DATE_EPOCH is unset and ${ROOT} has no git commit time to derive it from"
    exit 1
fi
export SOURCE_DATE_EPOCH

# No `command -v miosd` branch: unreachable at bake (task_962), and it ran the
# Python anyway. Below dispatches by path, never by lookup.

_libexec="${MIOS_LIBEXEC_DIR:-/usr/libexec/mios}"
if [[ -x "${_libexec}/mios-bake-plan" ]]; then
    mios_log "Using native ${_libexec}/mios-bake-plan"
    if ! "${_libexec}/mios-bake-plan"; then
        mios_err "failed to generate bake plan lists (native binary)"
        exit 1
    fi
elif [[ -x "${ROOT}/tools/native/target/release/mios-bake-plan" ]]; then
    mios_log "Using native tools/native target release binary"
    if ! "${ROOT}/tools/native/target/release/mios-bake-plan"; then
        mios_err "failed to generate bake plan lists (native binary)"
        exit 1
    fi
else
    mios_err "no native mios-bake-plan binary found (/usr/libexec/mios/mios-bake-plan or tools/native/target/release/mios-bake-plan)"
    exit 1
fi

mios_ok "Bake-plan lists projected"
exit 0
