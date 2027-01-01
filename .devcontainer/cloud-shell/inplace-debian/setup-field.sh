#!/usr/bin/env bash
# AI-hint: Entry command of the in-place Debian profile: checks that the reviewed bundle is present and runs its installer.
set -euo pipefail
bundle=/workspace/MiOS/.devcontainer/cloud-shell/inplace-debian
if [[ ! -r "$bundle/install.sh" || ! -r "$bundle/SHA256SUMS" ]]; then
    printf '%s\n' 'MiOS Debian setup source is missing: use a checkout containing the reviewed inplace-debian source delta.' >&2
    exit 1
fi
(cd "$bundle" && sha256sum -c SHA256SUMS)
bash "$bundle/install.sh"
bash "$bundle/verify.sh"
