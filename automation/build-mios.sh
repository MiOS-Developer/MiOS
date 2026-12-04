#!/usr/bin/env bash
# AI-hint: Older name of install-bootstrap.sh, which starts the one Linux installer.
# AI-related: automation/install-bootstrap.sh, installation/mios-install.sh
set -euo pipefail
exec bash "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/install-bootstrap.sh" "$@"
