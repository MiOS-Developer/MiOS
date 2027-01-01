#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Bakes the coderun-sandbox container image during the system build. It stages the mios-codemode-api.py shim so the container has everything it needs.
# AI-related: /etc/mios/containers/coderun-sandbox/Dockerfile, mios-codemode-api.py

set -euo pipefail
source "$(dirname "$0")/lib/common.sh"

log "54-bake: Baking mios-coderun-sandbox container image"

# A running machine builds the image in the store of the account that runs the sandbox;
# the switch below is about image builds alone.
if [[ "${MIOS_LIVE_APPLY:-0}" == 1 ]]; then
    exec bash /usr/libexec/mios/mios-ai-firstboot --sandbox-image
fi

if [[ "${MIOS_BAKE_BOUND_IMAGES:-0}" != "1" ]]; then
    log "  SKIP: bound image baking is disabled"
    exit 0
fi

if ! command -v podman >/dev/null 2>&1; then
    die "podman not found; native sandbox image cannot be baked"
fi

CTX="${CTX:-/ctx}"
SRC_DIR="${CTX}/etc/mios/containers/coderun-sandbox"
SHIM_SRC="${CTX}/usr/libexec/mios/mios-codemode-api.py"

if [[ ! -d "${SRC_DIR}" ]]; then
    die "Missing ${SRC_DIR}"
fi

# Reuse the service builder's export store and cache-backed scratch directory.
# Buildah cannot mount a nested context overlay on the default /var/tmp in a bake.
exec bash /usr/libexec/mios/57-mios-sys-build.sh --coderun-sandbox "${SRC_DIR}" "${SHIM_SRC}"
