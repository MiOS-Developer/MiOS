#!/usr/bin/env bash
# AI-hint: Converts this machine to MiOS with the one Linux installer: from the checkout this file is in, or from a fresh clone when it is piped to bash.
# AI-related: installation/mios-install.sh
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]:-/nonexistent/stdin}")/.." 2>/dev/null && pwd)" || repo=""
if [[ -z "$repo" || ! -f "${repo}/installation/mios-install.sh" ]]; then
    command -v git >/dev/null 2>&1 || sudo dnf install -y git
    repo="$(mktemp -d /var/tmp/mios-installer.XXXXXX)"
    git clone -q --depth 1 -- "${MIOS_REPO:-https://github.com/mios-dev/mios.git}" "$repo"
fi
target=fedora
if command -v bootc >/dev/null 2>&1 && bootc status --format=json 2>/dev/null | grep -Eq '"booted": *\{'; then
    target=bootc
fi
exec bash "${repo}/installation/mios-install.sh" "$target" "$@"
