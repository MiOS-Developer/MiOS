#!/usr/bin/env bash
# AI-hint: CI OCI rechunking step for optimal Day-2 updates (CONV-14).
# AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh

set -euo pipefail

RECHUNK_ENABLE="${MIOS_CONVERGE_IMAGE_RECHUNK_ENABLE:-false}"

if [[ "$RECHUNK_ENABLE" != "true" ]]; then
    echo "Rechunk disabled"
    exit 0
fi

ROOT="${MIOS_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}"
MIOS_TOML="${MIOS_TOML:-$ROOT/usr/share/mios/mios.toml}"

RECHUNK_MAX_LAYERS=$(python3 -c "
import tomllib
with open('$MIOS_TOML', 'rb') as f:
    cfg = tomllib.load(f)
print(cfg.get('build', {}).get('rechunk_max_layers', 67))
" 2>/dev/null || echo 67)

TARGET_IMAGE="${MIOS_IMAGE_NAME:-$(python3 -c "
import tomllib
with open('$MIOS_TOML', 'rb') as f:
    cfg = tomllib.load(f)
print(cfg.get('image', {}).get('local_tag', 'localhost/mios:latest'))
" 2>/dev/null || echo 'localhost/mios:latest')}"

# A composed Full image is already in its publication layout. Rechunking
# across the parent boundary would invalidate the verified layer prefix.
parent="$(podman image inspect --format '{{index .Config.Labels "io.mios.core.id"}}' "$TARGET_IMAGE")"
if [[ "$parent" == sha256:* ]]; then
    podman tag "$TARGET_IMAGE" "${TARGET_IMAGE}-rechunked"
    echo "Retained Core layers for ${TARGET_IMAGE}"
    exit 0
fi

SRC_DIGEST=$(podman inspect "${TARGET_IMAGE}" --format '{{.Digest}}' 2>/dev/null || echo "")

if [[ -n "$SRC_DIGEST" ]]; then
    podman unshare rpm-ostree experimental compose build-chunked-oci \
      --bootc --format-version=1 \
      --max-layers="${RECHUNK_MAX_LAYERS}" \
      --from="${SRC_DIGEST}" \
      --output "containers-storage:${TARGET_IMAGE}-rechunked"
fi

setfattr -n user.component -v ai-sidecar /usr/lib/mios/agent-pipe/ 2>/dev/null || true
setfattr -n user.component -v ai-sidecar /usr/share/mios/llamacpp/ 2>/dev/null || true
setfattr -n user.component -v llm-models /var/lib/mios/models/ 2>/dev/null || true

echo "Rechunked image created: ${TARGET_IMAGE}-rechunked"
exit 0
