#!/bin/bash
# AI-hint: Applies a signed image delta bundle and stages the rebuilt image with bootc. Off unless [converge.image].rechunk_enable is true; without the public key ([converge.image].delta_public_key) it refuses before it downloads anything.
# AI-related: usr/libexec/mios/mios-oci-delta-apply, usr/lib/systemd/system/mios-oci-delta-apply.service
set -euo pipefail
# shellcheck source=usr/lib/mios/log.sh
. /usr/lib/mios/log.sh

read -r enable key < <(PYTHONPATH=/usr/lib/mios python3 -c '
import mios_toml
image = (mios_toml.load_merged().get("converge") or {}).get("image") or {}
print("true" if image.get("rechunk_enable") is True else "false", image.get("delta_public_key") or "")
')
if [[ "$enable" != true ]]; then
    mios_skip "[converge.image].rechunk_enable is false: no delta update"
    exit 0
fi
if [[ ! -r "$key" ]]; then
    mios_err "no public key at ${key:-[converge.image].delta_public_key}: an unsigned image is never applied"
    exit 1
fi

work="$(mktemp -d /var/tmp/mios-delta.XXXXXX)"
trap 'rm -rf "$work"' EXIT
url="${MIOS_DELTA_BUNDLE_URL:?set MIOS_DELTA_BUNDLE_URL to the bundle: no MiOS service publishes one}"
curl -sSL --fail "$url" -o "$work/delta.tar"
mkdir "$work/old"
skopeo copy "containers-storage:localhost/mios:latest" "oci:$work/old" \
    || mios_warn "no current image to copy blocks from: the bundle must carry all of them"

/usr/libexec/mios/mios-oci-delta-apply "$work/old" "$work/new" "$work/delta.tar" --key "$key"

skopeo copy "oci:$work/new" "containers-storage:localhost/mios:edge-update"
bootc switch --transport containers-storage localhost/mios:edge-update
mios_ok "delta applied: the new image starts at the next boot"
