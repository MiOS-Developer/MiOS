#!/usr/bin/env bash
# AI-hint: shim for the `mios flatpaks` verb; exec's the native mios-flatpaks binary (tools/native/mios-flatpaks).
# AI-doc: usr/share/doc/mios/manual/mios.md
set -euo pipefail
for bin in "${MIOS_FLATPAKS_BIN:-}" /usr/bin/mios-flatpaks /usr/libexec/mios/mios-flatpaks; do
    if [ -n "$bin" ] && [ -x "$bin" ]; then exec "$bin" "$@"; fi
done
if bin="$(command -v mios-flatpaks 2>/dev/null)"; then exec "$bin" "$@"; fi
echo "mios-flatpaks: native binary not installed (build tools/native/mios-flatpaks)" >&2
exit 127
