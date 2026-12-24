#!/usr/bin/env bash
# AI-hint: Fails when the tracked Windows OEM logo (usr/share/mios/branding/mios-oem-logo.bmp and .json) is not what mios.toml renders.
# AI-related: tools/lib/native.sh, tools/native/mios-install/src/xbox/spec.rs, usr/share/mios/mios.toml
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
code=0
"$root/tools/lib/native.sh" mios-install run render_spec.py --check-fixture "$root" || code=$?
case "$code" in
0) echo "PASS the tracked OEM logo is the one mios.toml renders" ;;
127) echo "UNRUN: cargo build -p mios-install in tools/native" >&2 ;;
*) echo "FAIL the tracked OEM logo: rerun mios-install run render_spec.py --write-oem-logo" >&2 ;;
esac
exit "$code"
